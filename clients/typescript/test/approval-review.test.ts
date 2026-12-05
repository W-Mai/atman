import { expect, test } from "bun:test";
import { nextSelection, queueItems, queuePosition, reviewKey, scopeTabs, tabText } from "../web/approval-review.ts";

const key = (k: string, extra: object = {}) => ({ key: k, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, isComposing: false, ...extra });
const field = { inside: false, editable: true };
const page = { inside: false, editable: false };
const review = { inside: true, editable: false };

test("a, d and n decide or move from anywhere outside a text field", () => {
  expect(reviewKey(key("a"), page)).toBe("allow");
  expect(reviewKey(key("d"), page)).toBe("deny");
  expect(reviewKey(key("n"), review)).toBe("next");
  expect(reviewKey(key("a"), field)).toBeUndefined();
  expect(reviewKey(key("a", { ctrlKey: true }), page)).toBeUndefined();
  expect(reviewKey(key("a", { isComposing: true }), page)).toBeUndefined();
  expect(reviewKey(key("x"), page)).toBeUndefined();
});

test("Esc cancels the request only from inside the review", () => {
  expect(reviewKey(key("Escape"), review)).toBe("cancel");
  expect(reviewKey(key("Escape"), page)).toBeUndefined();
  expect(reviewKey(key("Escape"), field)).toBeUndefined();
});

const snapshot = { groups: [{ id: "g1" }], requests: [{ id: "r1" }, { id: "r2" }] } as never;

test("the queue lists groups first and next wraps around", () => {
  const items = queueItems(snapshot);
  expect(items).toEqual([{ kind: "group", id: "g1" }, { kind: "requests", ids: ["r1"] }, { kind: "requests", ids: ["r2"] }]);
  expect(queuePosition(items, { kind: "requests", ids: ["r1"] })).toEqual({ index: 2, total: 3 });
  expect(nextSelection(items, { kind: "requests", ids: ["r2"] })).toEqual({ kind: "group", id: "g1" });
  expect(nextSelection(items.slice(0, 1), items[0])).toBeUndefined();
  expect(nextSelection(items, undefined)).toBeUndefined();
  expect(queueItems(undefined)).toEqual([]);
});

test("scope tabs offer wider scopes only when the owner grants them", () => {
  const labels = (single: object | undefined, widen: boolean) => scopeTabs(single as never, widen).map(tab => tab.label);
  expect(labels({ sameToolGrant: true, samePathGrant: "src" }, true)).toEqual(["Current call", "Same tool", "Same path"]);
  expect(labels({ sameToolGrant: true }, true)).toEqual(["Current call", "Same tool"]);
  expect(labels({ sameToolGrant: false, samePathGrant: "src" }, true)).toEqual(["Current call"]);
  expect(labels({ sameToolGrant: true }, false)).toEqual(["Current call"]);
  expect(labels(undefined, true)).toEqual(["Current call"]);
  expect(tabText("Same tool", true)).toBe("[x] Same tool");
  expect(tabText("Same tool", false)).toBe("[ ] Same tool");
});

test("a waiting form or compact review moves to the wide block, and the rail keeps it otherwise", async () => {
  const { readFileSync } = await import("node:fs");
  const bench = readFileSync(new URL("../web/Workbench.svelte", import.meta.url), "utf8");
  expect(bench).toContain("{#if interactions && !interactions.attention}");
  expect(bench).toContain("<InteractionPanel wide view={interactions}");
  expect(bench).toContain("{#if approvals?.review || interactions?.attention}");
  const panel = readFileSync(new URL("../web/InteractionPanel.svelte", import.meta.url), "utf8");
  // Both blocks listen for a and d; the compact review claims its own presses first.
  expect(panel).toContain("event.stopPropagation();");
  expect(panel).toContain('if (event.key !== "a" && event.key !== "d") return;');
});

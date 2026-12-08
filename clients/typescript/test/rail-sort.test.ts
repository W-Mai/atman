import { afterAll, beforeAll, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { Window } from "happy-dom";
import { sortControl } from "../web/rail-sort.ts";

let win: Window;
const saved = globalThis.document;
beforeAll(() => {
  win = new Window({ url: "http://localhost/" });
  (globalThis as Record<string, unknown>).document = win.document;
});
afterAll(() => {
  (globalThis as Record<string, unknown>).document = saved;
  win.close();
});

test("a project's sort is one select with the three orders, not three buttons", () => {
  const picked: string[] = [];
  const row = sortControl({ root: "/p/a", label: "a" }, "oldest_first", (sort) => picked.push(sort), false);
  expect(row.querySelectorAll("button").length).toBe(0);
  const select = row.querySelector("select")!;
  expect(select.getAttribute("aria-label")).toBe("Sort Sessions in a");
  expect([...select.options].map((option) => option.textContent)).toEqual(["Newest first", "Oldest first", "Name A–Z"]);
  expect(select.value).toBe("oldest_first");
  select.value = "name_ascending";
  select.dispatchEvent(new win.Event("change") as unknown as Event);
  expect(picked).toEqual(["name_ascending"]);
  expect(row.querySelector(".loading-mark")).toBeNull();
  expect(sortControl({ root: "/p/a", label: "a" }, "newest_first", () => {}, true).querySelector('[role="status"]')).not.toBeNull();
});

test("the rail shows the sort only for a project with more than one Session, and the select fills its row", () => {
  const source = readFileSync(new URL("../web/workspace.ts", import.meta.url), "utf8");
  expect(source).toContain("modern && (project.count ?? 0) > 1");
  expect(source).not.toContain('"sort-tab"');
  const css = readFileSync(new URL("../web/rail.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.project-session-sort select \{ inline-size: 100%; min-block-size: var\(--row-h\);/);
  expect(css).toMatch(/\.project-session-sort select:is\(:hover, :focus-visible\) \{ background-color: var\(--hover\); \}/);
  expect(css).not.toContain(".sort-tab");
});

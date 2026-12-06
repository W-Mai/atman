import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { collectProblems, isNextKey, nextKeyContext, problemKey, stepProblem } from "../web/tool-problems.ts";

const call = (name: string, key?: string) => ({ kind: "tool_call", name, ...(key ? { approval_key: key } : {}) });
const result = (preview: string, over: object = {}) => ({ kind: "tool_result", failed: false, preview, ...over });
const unit = (key: string, ...parts: object[]) => ({ key, parts, origin: "durable", final: false, truncated: false });
const work = (key: string, ...units: object[]) => ({ kind: "work", key, units, folded: false }) as never;
const item = (key: string, ...units: object[]) => ({ kind: "item", key, units }) as never;

test("failed results are collected in reading order: tool errors, soft failures by the call's name, and unlinked shapes", () => {
  const rows = [
    work("w1",
      unit("u1", call("git.push", "a"), call("fs.read", "b"), call("test.run", "c")),
      unit("u2", result(JSON.stringify({ ok: false, output: "no" }), { call_key: "a" })),
      unit("u3", result("boom", { failed: true, call_key: "b" })),
      unit("u4", result(JSON.stringify({ exit: 0 }), { call_key: "c" }))),
    item("i1", unit("u5", result(JSON.stringify({ valid: false, errors: [] })))),
    work("w2", unit("u6", call("web.fetch", "d")), unit("u7", result(JSON.stringify({ status: 404 }), { call_key: "d" }))),
  ];
  expect(collectProblems(rows).map(p => [p.key, p.row, p.tool, p.reason])).toEqual([
    [problemKey("u2", 0), "w1", "git.push", "push failed"],
    [problemKey("u3", 0), "w1", "fs.read", "error"],
    [problemKey("u5", 0), "i1", "flow.check", "invalid"],
    [problemKey("u7", 0), "w2", "web.fetch", "http 404"],
  ]);
  // Without the call, a bare {status: 404} has no name and cannot be told from other JSON: it stays ok.
  expect(collectProblems([item("i2", unit("u8", result(JSON.stringify({ status: 404 }))))])).toEqual([]);
});

test("n steps to the next problem and wraps; with no current problem it starts at the first", () => {
  const list = ["a", "b", "c"].map(key => ({ key, row: "r", tool: undefined, reason: "error" }));
  expect(stepProblem(list, undefined)?.key).toBe("a");
  expect(stepProblem(list, "a")?.key).toBe("b");
  expect(stepProblem(list, "c")?.key).toBe("a");
  expect(stepProblem(list, "a", -1)?.key).toBe("c");
  expect(stepProblem(list, undefined, -1)?.key).toBe("c");
  expect(stepProblem(list, "gone")?.key).toBe("a");
  expect(stepProblem([], undefined)).toBeUndefined();
});

test("the n key belongs to the page only: not in fields, not with modifiers, not while a review or dialog owns it", () => {
  const key = (k: string, extra: object = {}) => ({ key: k, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, isComposing: false, ...extra });
  const page = { editable: false, blocked: false };
  expect(isNextKey(key("n"), page)).toBe(true);
  expect(isNextKey(key("N", { shiftKey: true }), page)).toBe(false);
  expect(isNextKey(key("n", { ctrlKey: true }), page)).toBe(false);
  expect(isNextKey(key("n", { isComposing: true }), page)).toBe(false);
  expect(isNextKey(key("n"), { editable: true, blocked: false })).toBe(false);
  expect(isNextKey(key("n"), { editable: false, blocked: true })).toBe(false);
  expect(isNextKey(key("x"), page)).toBe(false);
  expect(isNextKey(key("n", { shiftKey: true }), page)).toBe(false);
});

test("n works from the page body, and the gates see fields, menus, dialogs and an open review", () => {
  // `closest` answers for the selectors that the real element would match.
  const at = (...matches: string[]) => ({ closest: (selector: string) => matches.some(m => selector.includes(m)) ? {} as Element : null });
  const doc = (open?: string) => ({ querySelector: (selector: string) => open && selector.includes(open) ? {} as Element : null });
  expect(nextKeyContext(at(), doc())).toEqual({ editable: false, blocked: false });
  for (const field of ["textarea", "[contenteditable]", '[role="menu"]', '[role="combobox"]'])
    expect(nextKeyContext(at(field), doc()).editable).toBe(true);
  expect(nextKeyContext(at("dialog"), doc()).blocked).toBe(true);
  expect(nextKeyContext(at(), doc("dialog:modal")).blocked).toBe(true);
  expect(nextKeyContext(at(), doc("[data-approval-review]")).blocked).toBe(true);
  // The listener is on the window, not on the transcript section, so it hears the page.
  const pane = readFileSync(new URL("../web/ConversationPane.svelte", import.meta.url), "utf8");
  expect(pane).toContain("<svelte:window onkeydown={transcriptKey} />");
  expect(pane).not.toMatch(/<section[^>]*onkeydown/);
});

test("the pane wires the filter, the count and the key, and a failed row sits first in the focus order", () => {
  const pane = readFileSync(new URL("../web/ConversationPane.svelte", import.meta.url), "utf8");
  expect(pane).toContain('aria-pressed={filter === "problems"}');
  expect(pane).toContain("[n] next problem");
  expect(pane).toContain("onkeydown={transcriptKey}");
  // In problems mode only failed members, groups with a failure and Work rows with a problem remain.
  expect(pane).toContain('{#if filter === "all" || status.tone === "bad"}');
  expect(pane).toContain('{#if filter === "all" || summary.failures > 0}');
  expect(pane).toContain('filter === "problems" && !problemRows.has(row.key)');
  // The filter bar belongs to the Work (or the flat steps before it) that holds problems, not to the top of the transcript:
  // it is drawn first inside each, so Tab reaches it before the steps.
  expect(pane).toContain("{#if problemRows.has(row.key)}{@render problemBar(row.key)}{/if}");
  expect(pane.slice(pane.indexOf('<div class="transcript-nav">'), pane.indexOf("</section>"))).not.toContain('class="problem-filter"');
});

test("a long result cut at the preview limit is still counted as a problem, and its card is red", async () => {
  const cutText = (value: unknown) => JSON.stringify(value).slice(0, 2048);
  const preview = cutText({ exit: 101, framework: "cargo", stdout_tail: "x".repeat(5000) });
  const rows = [work("w", unit("u1", call("test.run", "a")), unit("u2", result(preview, { call_key: "a", preview_truncated: true })))];
  expect(collectProblems(rows).map(p => [p.tool, p.reason])).toEqual([["test.run", "exit 101"]]);
  const { buildCard } = await import("../web/tool-card.ts");
  expect(buildCard("test.run", { failed: false, preview, clipped: true }).failed).toBe(true);
  expect(buildCard("test.run", { failed: false, preview: cutText({ exit: 0, stdout_tail: "x".repeat(5000) }), clipped: true }).failed).toBe(false);
});

test("the problems filter says when nothing failed and does not force tool groups open", () => {
  const pane = readFileSync(new URL("../web/ConversationPane.svelte", import.meta.url), "utf8");
  expect(pane).toContain('<small role="status">No failed tool results.</small>');
  expect(pane).toContain('{#if filter === "problems" && problems.length === 0}');
  expect(pane).toContain('<details class="tool-group">');
  expect(pane).not.toContain('open={filter === "problems"}');
});

test("a result names its own tool and flag, so a call on an earlier page and a bare shape no longer guess", () => {
  const cut = JSON.stringify({ output: "x".repeat(3000), exit_code: 2 }).slice(0, 2048);
  const rows = [
    // No call in the page: the daemon's name and flag decide, including a key behind the cut.
    item("i1", unit("u1", result(cut, { tool: "bash.spawn", soft_failed: true }))),
    // A foreign `{ok, output}` JSON from a tool the daemon named is not a push failure.
    item("i2", unit("u2", result(JSON.stringify({ ok: false, output: "x" }), { tool: "fs.read" }))),
    // An old daemon names nothing, and the shape is still read.
    item("i3", unit("u3", result(JSON.stringify({ valid: false, errors: [] })))),
  ];
  expect(collectProblems(rows).map(p => [p.key, p.tool, p.reason])).toEqual([
    [problemKey("u1", 0), "bash.spawn", "failed"],
    [problemKey("u3", 0), "flow.check", "invalid"],
  ]);
});

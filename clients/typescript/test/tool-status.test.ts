import { expect, test } from "bun:test";
import { STATUS, callStatus, resultFailure, resultStatus, toolResultFailed } from "../web/tool-status.ts";

const json = (value: unknown) => JSON.stringify(value);

test("soft failures count as failed, with the terminal's rule per tool", () => {
  expect(toolResultFailed("git.push", json({ ok: false, output: "rejected" }))).toBe(true);
  expect(toolResultFailed("git.push", json({ ok: true }))).toBe(false);
  expect(toolResultFailed("flow.check", json({ valid: false, errors: [] }))).toBe(true);
  expect(toolResultFailed("flow.check", json({ valid: true }))).toBe(false);
  expect(toolResultFailed("web.fetch", json({ status: 404, body: "" }))).toBe(true);
  expect(toolResultFailed("web.fetch", json({ status: 399 }))).toBe(false);
  expect(toolResultFailed("web.fetch", json({ status: 200 }))).toBe(false);
  expect(toolResultFailed("test.run", json({ exit: 101 }))).toBe(true);
  expect(toolResultFailed("test.run", json({ exit: 0, timed_out: true }))).toBe(true);
  expect(toolResultFailed("test.run", json({ exit: 0 }))).toBe(false);
  expect(toolResultFailed("flow.result", json({ completion: { result: { kind: "failed" } } }))).toBe(true);
  expect(toolResultFailed("flow.result", json({ completion: { result: { kind: "returned" } } }))).toBe(false);
});

test("bash fails on a non-zero exit, a timeout or a launch failure, not on a user kill", () => {
  for (const tool of ["bash.spawn", "bash.status"]) {
    expect(toolResultFailed(tool, json({ exit_code: 2 }))).toBe(true);
    expect(toolResultFailed(tool, json({ exit_code: 0 }))).toBe(false);
    expect(toolResultFailed(tool, json({ status: "timed_out" }))).toBe(true);
    expect(toolResultFailed(tool, json({ status: "failed" }))).toBe(true);
    expect(toolResultFailed(tool, json({ status: "killed" }))).toBe(false);
    expect(toolResultFailed(tool, json({ status: "running" }))).toBe(false);
  }
  expect(toolResultFailed("bash.output", json({ status: "timed_out" }))).toBe(true);
  // A chunk read ignores the exit code.
  expect(toolResultFailed("bash.output", json({ exit_code: 1 }))).toBe(false);
});

test("MCP results are matched by shape, but only for mcp tools", () => {
  expect(toolResultFailed("mcp.call", json({ is_error: true, raw: {} }))).toBe(true);
  expect(toolResultFailed("mcp.call", json({ isError: true, content: [] }))).toBe(true);
  expect(toolResultFailed("mcp.call", json({ is_error: true }))).toBe(false);
  expect(toolResultFailed("mcp.status", json([{ name: "a" }]))).toBe(false);
  expect(toolResultFailed("fs.read", json({ isError: true, content: "x" }))).toBe(false);
});

test("text that is not a JSON object, an unknown tool, and skipped hunks do not fail", () => {
  expect(toolResultFailed("git.push", "ok: false")).toBe(false);
  expect(toolResultFailed("git.push", json([false]))).toBe(false);
  expect(toolResultFailed("git.push", "")).toBe(false);
  expect(toolResultFailed("git.push", null)).toBe(false);
  expect(toolResultFailed("fs.read", json({ ok: false }))).toBe(false);
  expect(toolResultFailed("hunk.apply", json({ applied_hunks: [], skipped_hunks: [1] }))).toBe(false);
});

test("a row shows glyph, word and tone, and the tool's own error always wins", () => {
  expect(resultStatus("git.push", { failed: false, preview: json({ ok: true }) })).toEqual(STATUS.ok);
  expect(resultStatus("git.push", { failed: false, preview: json({ ok: false }) })).toEqual({ glyph: "✗", word: "push failed", tone: "bad" });
  expect(resultStatus("test.run", { failed: false, preview: json({ exit: 3 }) }).word).toBe("exit 3");
  expect(resultStatus("web.fetch", { failed: true, preview: "boom" })).toEqual(STATUS.failed);
  expect(resultFailure(undefined, { failed: false, preview: json({ ok: false }) })).toBeUndefined();
});

test("a call without a result is waiting, running, or has no result yet", () => {
  const base = { tool: "bash.spawn", waiting: false, running: false, linked: true };
  expect(callStatus({ ...base, waiting: true, running: true })).toEqual(STATUS.waiting);
  expect(callStatus({ ...base, running: true })).toEqual(STATUS.running);
  expect(callStatus(base)).toEqual(STATUS.pending);
  expect(callStatus({ ...base, linked: false })).toEqual(STATUS.call);
  expect(callStatus({ ...base, result: { failed: false, preview: json({ exit_code: 0 }) } })).toEqual(STATUS.ok);
  expect(callStatus({ ...base, waiting: true, result: { failed: true } })).toEqual(STATUS.failed);
});

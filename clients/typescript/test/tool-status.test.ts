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

// The daemon keeps the first 2048 bytes of a result; a longer JSON result is cut in the middle of a value.
const cut = (value: unknown) => new TextDecoder().decode(new TextEncoder().encode(json(value)).slice(0, 2048)).replace(/\uFFFD+$/, "");
const long = "x".repeat(5000);

test("a failure key before the cut still fails the row, in the daemon's key order", () => {
  const cases: [string, unknown, string][] = [
    ["bash.spawn", { handle: "h", status: "exited", exit_code: 2, output: long }, "exit 2"],
    ["bash.status", { handle: "h", status: "failed", output: long }, "failed"],
    ["bash.output", { handle: "h", status: "timed_out", chunk: long }, "timed out"],
    ["git.push", { ok: false, remote: "o", branch: "b", output: long }, "push failed"],
    ["web.fetch", { status: 404, body: long }, "http 404"],
    ["test.run", { exit: 101, framework: "cargo", stdout_tail: long }, "exit 101"],
    ["test.run", { exit: 0, timed_out: true, stdout_tail: long }, "timed out"],
    ["flow.check", { valid: false, errors: [{ message: long }] }, "invalid"],
    ["flow.result", { completion: { result: { kind: "failed", value: long } } }, "child failed"],
    ["mcp.a.b", { text: "t", is_error: true, raw: { content: [{ text: long }] } }, "mcp error"],
  ];
  for (const [tool, value, word] of cases) {
    const preview = cut(value);
    expect(preview.length < json(value).length).toBe(true);
    expect(resultStatus(tool, { failed: false, preview })).toEqual({ glyph: "✗", word, tone: "bad" });
  }
});

test("a cut result that succeeded, or whose key is cut away, does not fail", () => {
  expect(resultFailure("git.push", { failed: false, preview: cut({ ok: true, output: long }) })).toBeUndefined();
  expect(resultFailure("web.fetch", { failed: false, preview: cut({ status: 200, body: long }) })).toBeUndefined();
  expect(resultFailure("test.run", { failed: false, preview: cut({ exit: 0, stdout_tail: long }) })).toBeUndefined();
  // The key comes after the cut: unknown, so not failed (needs a daemon field).
  expect(resultFailure("bash.spawn", { failed: false, preview: cut({ output: long, exit_code: 2 }) })).toBeUndefined();
  expect(resultFailure("mcp.a.b", { failed: false, preview: cut({ text: long, is_error: true, raw: {} }) })).toBeUndefined();
  // A number that touches the cut is not read: `40` may be `404`.
  expect(resultFailure("web.fetch", { failed: false, preview: '{"status":40' })).toBeUndefined();
  expect(resultFailure("web.fetch", { failed: false, preview: '{"status":404' })).toBeUndefined();
  expect(resultFailure("web.fetch", { failed: false, preview: '{"status":404,' })).toBe("http 404");
});

test("the cut reader keeps only top-level keys and ignores quoted look-alikes", () => {
  expect(resultFailure("git.push", { failed: false, preview: json({ output: '"ok": false, \\"ok\\": false', ok: true }).slice(0, 60) })).toBeUndefined();
  expect(resultFailure("git.push", { failed: false, preview: '{"output":"a \\" quote","nested":{"ok":false},"x":"' })).toBeUndefined();
  expect(resultFailure("git.push", { failed: false, preview: "plain text {\"ok\":false," })).toBeUndefined();
  expect(resultFailure("git.push", { failed: false, preview: '{"ok":false,"output":"' + "[".repeat(3000) })).toBe("push failed");
});

test("the daemon's verdict decides when it named the tool, including a key behind the cut", () => {
  const behind = cut({ output: long, exit_code: 2 });
  // Behind the cut the scan cannot see it; the daemon's flag can.
  expect(resultFailure("bash.spawn", { failed: false, preview: behind })).toBeUndefined();
  expect(resultFailure(undefined, { failed: false, preview: behind, tool: "bash.spawn", soft_failed: true })).toBe("failed");
  expect(resultFailure(undefined, { failed: false, preview: cut({ text: long, is_error: true, raw: {} }), tool: "mcp.a.b", soft_failed: true })).toBe("mcp error");
  // The reason word comes from the preview when its key is still there.
  expect(resultFailure(undefined, { failed: false, preview: json({ exit: 101 }), tool: "test.run", soft_failed: true })).toBe("exit 101");
  // A named tool with no flag is not failed, even when the scan of the preview would say so.
  expect(resultFailure("git.push", { failed: false, preview: json({ ok: false }), tool: "git.push" })).toBeUndefined();
  expect(resultFailure("git.push", { failed: false, preview: json({ ok: false }), tool: "git.push", soft_failed: false })).toBeUndefined();
  // The tool's own error wins, and an old daemon (no tool, no flag) keeps the scan.
  expect(resultFailure(undefined, { failed: true, tool: "git.push" })).toBe("error");
  expect(resultFailure("git.push", { failed: false, preview: json({ ok: false }) })).toBe("push failed");
  expect(resultFailure("git.push", { failed: false, preview: json({ ok: false }), tool: null })).toBe("push failed");
  // The daemon's tool name beats the name of the linked call.
  expect(resultFailure("fs.read", { failed: false, preview: json({ exit: 1 }), tool: "test.run", soft_failed: true })).toBe("exit 1");
});

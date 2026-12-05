import { expect, test } from "bun:test";
import { inputRows } from "../web/tool-input.ts";
import { HIDDEN } from "../web/tool-safe.ts";

test("the field that says most about the tool comes first", () => {
  const input = { cwd: "/work", cmd: "ls -la", path: "a" };
  expect(inputRows("bash.spawn", input).map(row => row.label)).toEqual(["cmd", "cwd", "path"]);
  expect(inputRows("fs.read", input).map(row => row.label)).toEqual(["path", "cmd", "cwd"]);
  expect(inputRows("web.fetch", { query: "q", url: "https://h.example/x" }).map(row => row.label)).toEqual(["url", "query"]);
  expect(inputRows("flow.spawn", { name: "n", handle: "h" }).map(row => row.label)).toEqual(["handle", "name"]);
});

test("a path list is joined and a value that is not text is skipped", () => {
  expect(inputRows("fs.read", { paths: ["a.rs", 7, "b.rs"], cwd: 5, name: null, query: ["x", "y"] }))
    .toEqual([{ label: "paths", value: "a.rs, b.rs" }, { label: "query", value: "x, y" }]);
});

test("a name the daemon does not list is never shown, even when it is sent", () => {
  const rows = inputRows("fs.write", { path: "a", content: "body text", token: "t", env: { A: "b" }, new_str: "x", __proto__: { path: "inherited" } });
  expect(rows).toEqual([{ label: "path", value: "a" }]);
  expect(inputRows("fs.write", Object.create({ path: "inherited" }))).toEqual([]);
});

test("the page masks again what the daemon already masked", () => {
  const rows = inputRows("bash.spawn", { cmd: "API_KEY=abc123 psql https://bob:pw@h.example/x?token=t0k3n", url: "https://u:p@h.example/y" });
  const text = JSON.stringify(rows);
  for (const secret of ["abc123", "bob:pw", "t0k3n", "u:p"]) expect(text).not.toContain(secret);
  expect(rows[0]!.value).toContain(`API_KEY=${HIDDEN}`);
});

test("control codes are dropped and at most six rows are shown", () => {
  expect(inputRows("bash.spawn", { cmd: "\u001b[31mls\u001b[0m" })).toEqual([{ label: "cmd", value: "ls" }]);
  const all = { path: "1", paths: "2", file: "3", target: "4", cmd: "5", command: "6", cwd: "7", url: "8", query: "9" };
  expect(inputRows("other", all)).toHaveLength(6);
});

test("nothing is shown for an input that is absent or not an object", () => {
  for (const input of [undefined, null, "path", ["path"], 3]) expect(inputRows("fs.read", input)).toEqual([]);
  expect(inputRows("fs.read", { path: "   " })).toEqual([]);
});

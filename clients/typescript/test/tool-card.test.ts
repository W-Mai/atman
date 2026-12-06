import { expect, test } from "bun:test";
import { buildCard, diffPreviewRows, inferTool, parseDiff, pickColumns, type Card } from "../web/tool-card.ts";
import { HIDDEN } from "../web/tool-safe.ts";

const ok = (value: unknown) => ({ failed: false, preview: typeof value === "string" ? value : JSON.stringify(value) });
const flat = (card: Card): string => {
  if (card.kind === "summary") return [card.heading, card.subject, ...card.right.map(s => s.text), ...card.rows.map(r => r.map(s => s.text).join(""))].join("\n");
  if (card.kind === "table") return [card.heading, ...card.rows.map(r => r.cells.map(c => c.map(s => s.text).join("")).join("|"))].join("\n");
  if (card.kind === "diff") return card.lines.map(l => l.text).join("\n");
  return card.lines.join("\n");
};

test("git.push with ok:false is a red push-failed card whose rejected line is an error", () => {
  const card = buildCard("git.push", ok({ ok: false, remote: "origin", branch: "main", output: "To host\n ! [rejected] main -> main\nhint: pull first" }));
  expect(card).toMatchObject({ kind: "summary", glyph: "✗", heading: "push failed", subject: "origin/main", tone: "error", failed: true });
  if (card.kind !== "summary") throw new Error();
  expect(card.rows.map(r => r[0]!.tone)).toEqual(["value", "error", "meta"]);
  expect(buildCard("git.push", ok({ ok: true, output: "done" }))).toMatchObject({ glyph: "✓", heading: "pushed", failed: false });
});

test("flow.check lists errors and warnings with their counts", () => {
  const card = buildCard("flow.check", ok({ valid: false, errors: [{ message: "no start", kind: "syntax", flow: "a.at" }], warnings: [{ message: "unused" }] }));
  expect(card).toMatchObject({ heading: "flow invalid", failed: true });
  expect(flat(card)).toContain("1 error");
  expect(flat(card)).toContain("syntax · a.at");
});

test("test.run shows exit, counts and failed names from one cargo result line", () => {
  const stdout = "test a ... ok\ntest b::c ... FAILED\ntest result: FAILED. 41 passed; 3 failed; 1 ignored; 0 measured";
  const card = buildCard("test.run", ok({ exit: 101, framework: "cargo", duration_ms: 2500, stdout_tail: stdout, cmd: "cargo test" }));
  expect(card).toMatchObject({ heading: "tests failed", failed: true });
  const text = flat(card);
  expect(text).toContain("exit 101");
  expect(text).toContain("2.5s");
  expect(text).toContain("41 passed  ·  3 failed  ·  1 ignored");
  expect(text).toContain("✗  b::c");
  expect(text).toContain("$  cargo test");
  expect(flat(buildCard("test.run", ok({ exit: 0, framework: "cargo", stdout_tail: stdout + "\ntest result: ok. 1 passed; 0 failed; 0 ignored" })))).not.toContain("41 passed");
});

test("plan.read is a checklist with a progress bar", () => {
  const card = buildCard("plan.read", ok("# Plan: Ship cards\n_id: ship · 1/3 done_\n- [x] one\n- [ ] two\n- [ ] three"));
  expect(card).toMatchObject({ kind: "summary", heading: "plan", subject: "Ship cards", glyph: "◇" });
  if (card.kind !== "summary") throw new Error();
  expect(card.rows.map(r => r.map(s => s.text).join(""))).toEqual(["id  ship", "[x] one", "[ ] two", "[ ] three"]);
  expect(card.right.map(s => s.text).join("")).toBe("▰▰▱▱▱▱ 1/3");
  expect(buildCard("plan.read", ok("# Plan: x\n- [x] a"))).toMatchObject({ glyph: "✓" });
  expect(buildCard("plan.read", ok(""))).toMatchObject({ heading: "no plan" });
});

test("git.status is a table with an area, a change and a path column", () => {
  const card = buildCard("git.status", ok({ staged: [{ path: "a.rs", status: "modified" }], unstaged: [{ path: "a.rs", status: "deleted" }], untracked: ["n.txt"] }));
  expect(card.kind).toBe("table");
  expect(flat(card)).toBe("status\nstaged|modified|a.rs\nunstaged|deleted|a.rs\nnew|new|n.txt");
  expect(buildCard("git.status", ok({ staged: [], unstaged: [], untracked: [] }))).toMatchObject({ headers: [{ count: "clean" }] });
});

test("tables drop low-priority columns at narrow widths, and keep the others", () => {
  const card = buildCard("web.search", ok([{ title: "Rust book", url: "https://www.rust-lang.org/learn", snippet: "Learn Rust with the book" }]));
  if (card.kind !== "table") throw new Error();
  const names = (width: number) => pickColumns(card.columns, card.rows, width).map(c => card.columns[c.index]!.label);
  expect(names(100)).toEqual(["#", "title", "site", "snippet"]);
  expect(names(40)).toEqual(["title", "site"]);
  expect(names(24)).toEqual(["title"]);
  for (const width of [24, 40, 60, 100]) {
    const picked = pickColumns(card.columns, card.rows, width);
    expect(picked.reduce((sum, c) => sum + c.width, 0) + 2 * (picked.length - 1)).toBeLessThanOrEqual(width);
  }
  // Flex columns take what is left over.
  const wide = pickColumns(card.columns, card.rows, 100);
  expect(wide.reduce((sum, c) => sum + c.width, 0) + 2 * (wide.length - 1)).toBe(100);
});

test("a remote URL loses its login and secret query value in the table and its details", () => {
  const card = buildCard("git.remote.list", ok([{ name: "origin", url: "https://u:p@h.example/r.git?token=abc" }]));
  if (card.kind !== "table") throw new Error();
  expect(flat(card)).not.toContain("u:p");
  expect(JSON.stringify(card)).not.toContain("token=abc");
  expect(card.rows[0]!.details[0]!.value).toBe(`https://h.example/r.git?token=${HIDDEN}`);
});

test("a unified diff has numbered rows and a bounded preview around the changes", () => {
  const lines = parseDiff("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -3,3 +3,3 @@\n keep\n-old\n+new\n tail\n");
  expect(lines.map(l => [l.kind, l.old, l.new])).toEqual([
    ["meta", undefined, undefined], ["meta", undefined, undefined], ["meta", undefined, undefined], ["hunk", undefined, undefined],
    ["ctx", 3, 3], ["del", 4, undefined], ["add", undefined, 4], ["ctx", 5, 5]]);
  const long = parseDiff("@@ -1,60 +1,60 @@\n" + Array.from({ length: 60 }, (_, i) => i === 30 ? "-x\n+y" : ` c${i}`).join("\n"));
  const shown = diffPreviewRows(long);
  expect(shown.length).toBeLessThanOrEqual(15);
  expect(shown.length).toBeGreaterThan(8);
  expect(shown.some(at => long[at]!.kind === "add")).toBe(true);
  expect(diffPreviewRows(lines)).toEqual(lines.map((_, at) => at));
  const card = buildCard("git.diff", ok({ diff: "@@ -1 +1 @@\n-a\n+b" }));
  expect(card).toMatchObject({ kind: "diff", title: "git diff" });
  expect(buildCard("fs.edit", ok({ path: "src/x.rs", diff: "@@ -1 +1 @@\n-a\n+b" }))).toMatchObject({ kind: "diff", title: "src/x.rs" });
});

test("an unknown shape is a readable key/value card, never raw JSON, and credentials stay hidden", () => {
  const card = buildCard("custom.tool", ok({ name: "srv", api_key: "sk-live-1", max_tokens: 5, error: { code: 3, message: "denied" }, tags: ["a", "b"] }));
  if (card.kind !== "summary") throw new Error();
  const text = flat(card);
  expect(text).not.toContain("sk-live-1");
  expect(text).not.toContain('"');
  expect(text).toMatch(new RegExp(`api_key +${HIDDEN}  hidden`));
  expect(text).toMatch(/max_tokens +5/);
  expect(text).toContain("code  3");
  expect(text).toContain("tags");
  expect(text).toContain("a, b");
});

test("text and a preview cut off at the limit become a cleaned text card with the secrets hidden", () => {
  const cut = buildCard("custom.tool", { failed: false, preview: `\u001b[1m{"env":{"TOKEN_KEY":"abc","name":"n"},"password":"unfini`, clipped: true });
  expect(cut).toMatchObject({ kind: "text", clipped: true });
  expect(flat(cut)).not.toContain("unfini");
  expect(flat(cut)).not.toContain("\u001b");
  expect(buildCard("bash.output", ok("just text"))).toMatchObject({ kind: "text", lines: ["just text"] });
});

test("a tool error is a red card with its message and an MCP error shows the server's text", () => {
  expect(buildCard("fs.read", { failed: true, preview: "no such file" })).toMatchObject({ kind: "summary", glyph: "✗", tone: "error", failed: true });
  const mcp = buildCard("mcp.call", { failed: true, preview: JSON.stringify({ is_error: true, raw: { content: [{ type: "text", text: "rate limited" }] } }) });
  expect(flat(mcp)).toContain("rate limited");
  const soft = buildCard("mcp.call", ok({ is_error: true, raw: { content: [{ type: "text", text: "bad input" }] } }));
  expect(soft).toMatchObject({ glyph: "✗", failed: true });
});

test("bash results show the exit state and err lines in the error tone", () => {
  const card = buildCard("bash.spawn", ok({ handle: "b1", exit_code: 2, output: "[out] hi\n[err] boom" }));
  expect(card).toMatchObject({ glyph: "✗", heading: "exit 2", subject: "b1" });
  if (card.kind !== "summary") throw new Error();
  expect(card.rows.map(r => [r[0]!.text, r[0]!.tone])).toEqual([["hi", "value"], ["boom", "error"]]);
  expect(buildCard("bash.spawn", ok({ handle: "b1", exit_code: 0, output: "" }))).toMatchObject({ glyph: "✓", heading: "exit 0" });
  expect(buildCard("bash.status", ok({ handle: "b1", status: "timed_out" }))).toMatchObject({ heading: "timed out", failed: true });
});

test("a result without a call is recognised by an unmistakable shape only", () => {
  expect(inferTool({ ok: false, output: "x" }, "")).toBe("git.push");
  expect(inferTool({ valid: true, errors: [] }, "")).toBe("flow.check");
  expect(inferTool([{ title: "t", url: "u" }], "")).toBe("web.search");
  expect(inferTool({ ok: false }, "")).toBeUndefined();
  expect(inferTool([{ name: "n" }], "")).toBeUndefined();
  expect(buildCard(undefined, ok({ ok: false, output: "no" }))).toMatchObject({ heading: "push failed" });
});

test("a failed or timed-out bash.output reddens the card like its row", () => {
  for (const status of ["failed", "timed_out"]) {
    const card = buildCard("bash.output", ok({ handle: "h", status, chunk: "x", eof: true }));
    expect(card.failed).toBe(true);
    expect(card.kind === "summary" && card.tone).toBe("error");
  }
  expect(buildCard("bash.output", ok({ handle: "h", status: "running", chunk: "x", eof: false })).failed).toBe(false);
});

test("widths and cuts count display cells, so a wide character takes two", async () => {
  const { chars, take } = await import("../web/tool-card.ts");
  expect(chars("abc")).toBe(3);
  expect(chars("提交信息")).toBe(8);
  expect(chars("e\u0301")).toBe(1);
  expect(chars("ｆｕｌｌ")).toBe(8);
  expect(take("提交信息", 5)).toBe("提交");
  expect(take("a提交", 2)).toBe("a");
  expect(take("abc", 10)).toBe("abc");
  const commits = { commits: [{ sha: "abcdef1234", message: "修复登录页面的错误并添加测试", author: "a <b>", date: "1700000000", stats: { insertions: 1, deletions: 2, files: 1 } }] };
  const card = buildCard("git.log", ok(commits));
  if (card.kind !== "table") throw new Error("expected a table");
  const message = pickColumns(card.columns, card.rows, 200).find(c => card.columns[c.index]!.label === "message");
  expect(message!.width).toBeGreaterThan(14);
});

test("a named tool is never replaced by a guess from the shape", async () => {
  const { resolveTool } = await import("../web/tool-card.ts");
  const shape = JSON.stringify({ ok: false, output: "x" });
  expect(resolveTool(undefined, shape)).toBe("git.push");
  expect(resolveTool(undefined, shape, "fs.read")).toBe("fs.read");
  expect(resolveTool("web.fetch", shape, "fs.read")).toBe("fs.read");
  expect(resolveTool("fs.read", shape)).toBe("fs.read");
  expect(resolveTool(undefined, shape, null)).toBe("git.push");
  // The card follows the daemon's flag even when the preview alone looks fine.
  const card = buildCard("test.run", { failed: false, preview: "stdout without json", tool: "test.run", soft_failed: true });
  expect(card).toMatchObject({ kind: "text", failed: true });
});

test("fs.read names its path and numbers its lines; a sliced read starts at its own line", () => {
  const card = buildCard("fs.read", ok("one\ntwo\nthree\n"), { path: "/w/a.txt" });
  expect(card).toMatchObject({ kind: "summary", glyph: "◇", heading: "read", subject: "/w/a.txt" });
  expect(flat(card)).toContain("lines 1–3 / 3");
  expect(flat(card)).toContain("1 │ one");
  const sliced = buildCard("fs.read", ok("[fs.read(/w/a.txt): lines 10-11 of 40]\nten\neleven\n"), { path: "/w/a.txt", offset: 10 });
  expect(flat(sliced)).toContain("lines 10–11 / 40");
  expect(flat(sliced)).toContain("10 │ ten");
  expect(flat(buildCard("fs.read", ok("a\nb"), undefined))).toContain("file");
  const cut = buildCard("fs.read", { failed: false, preview: "a\nb\n", clipped: true }, { path: "/w/a.txt" });
  expect(flat(cut)).toContain("2 lines · truncated");
});

test("fs.list counts its entries under the directory; a cut list keeps the complete entries and says so", () => {
  const card = buildCard("fs.list", ok(["/w/a", "/w/b"]), { path: "/w" });
  expect(card).toMatchObject({ heading: "list", subject: "/w" });
  expect(flat(card)).toContain("2 entries");
  const cut = buildCard("fs.list", { failed: false, preview: '["/w/a","/w/b","/w/c', clipped: true }, { path: "/w" });
  expect(flat(cut)).toContain("2+ entries");
  expect(flat(cut)).not.toContain("/w/c");
  expect(flat(cut)).toContain("preview clipped");
  expect(flat(buildCard("fs.list", ok([]), { path: "/w" }))).toContain("(empty directory)");
});

test("fs.grep shows the pattern, the matches per file with line numbers and a › on the hit, never raw JSON", () => {
  const hit = (file: string, line: number) => ({ file, line, before: ["before"], match: "the match", after: ["after"] });
  const card = buildCard("fs.grep", ok([hit("/w/a.rs", 5), hit("/w/a.rs", 20), hit("/w/b.rs", 1)]), { path: "/w", pattern: "match" });
  expect(card).toMatchObject({ heading: "search", subject: "match" });
  const text = flat(card);
  expect(text).toContain("3 matches · /w");
  expect(text).toContain("›5 │ the match");
  expect(text).toContain(" 4 │ before");
  expect(text.match(/\/w\/a\.rs/g)?.length).toBe(1);
  expect(text).not.toContain('"file"');
  // A preview cut in the middle of the third hit keeps the two complete ones.
  const json = JSON.stringify([hit("/w/a.rs", 5), hit("/w/a.rs", 20), hit("/w/b.rs", 1)]);
  const cut = buildCard("fs.grep", { failed: false, preview: json.slice(0, json.length - 30), clipped: true }, { path: "/w", pattern: "match" });
  expect(flat(cut)).toContain("2+ matches");
  expect(flat(cut)).not.toContain('"file"');
  expect(flat(buildCard("fs.grep", ok([]), { path: "/w", pattern: "x" }))).toContain("No matches");
});

test("a failed file tool is an error card named by its path, with the tool on the right", () => {
  const card = buildCard("fs.read", { failed: true, preview: "No such file" }, { path: "/w/none.txt" });
  expect(card).toMatchObject({ kind: "summary", glyph: "✗", heading: "error", subject: "/w/none.txt", failed: true });
  expect(card.kind === "summary" && card.right[0]?.text).toBe("fs.read");
});

test("a one-file diff card does not repeat the file in its --- and +++ lines; a git diff keeps them", () => {
  const diff = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n-hi\n+hello\n+world\n";
  const edit = buildCard("fs.edit", ok({ path: "/w/a.txt", diff }));
  expect(edit.kind === "diff" && edit.title).toBe("/w/a.txt");
  expect(edit.kind === "diff" && edit.lines.map(line => line.kind)).toEqual(["hunk", "del", "add", "add"]);
  const git = buildCard("git.diff", ok({ diff }));
  expect(git.kind === "diff" && git.lines.some(line => line.kind === "meta")).toBe(true);
});

test("media tools show the saved file or the started video as the terminal card does", () => {
  const saved = buildCard("image.generate", ok({
    kind: "image", model: "img-1", shown_to_model: false,
    files: [{ path: "/Users/a/.atman/s1/media/0123456789abcdef0123456789abcdef.png", mime: "image/png", bytes: 245760 }],
  }));
  expect(saved).toMatchObject({ kind: "table", heading: "image" });
  if (saved.kind !== "table") throw new Error();
  expect(saved.headers[0]!.count).toBe("1 file saved");
  expect(flat(saved)).toContain("image/png|0123456789abcdef0123456789abcdef.png|240 KB");
  expect(saved.rows[0]!.details[0]).toEqual({ label: "path", value: "/Users/a/.atman/s1/media/0123456789abcdef0123456789abcdef.png" });

  const speech = buildCard("audio.generate", ok({ kind: "audio", model: "tts", characters: 11, files: [{ path: "/s/media/a.mp3", mime: "audio/mpeg", bytes: 900 }] }));
  if (speech.kind !== "table") throw new Error();
  expect(speech.heading).toBe("audio");
  expect(speech.rows[0]!.details.at(-1)).toEqual({ label: "text", value: "11 characters" });

  const started = buildCard("video.generate", ok({ kind: "video", status: "running", model: "v", seconds: 5, handle: "media_ab12cd34", task_id: "t-1" }));
  if (started.kind !== "table") throw new Error();
  expect(started.headers[0]!.count).toBe("started · result follows");
  expect(flat(started)).toContain("video|◐ running · media_ab12cd34|5 s");

  // Text from the result stays on one clean line; another shape keeps the generic card.
  const rude = buildCard("image.generate", ok({ kind: "image", files: [{ path: "/s/\u001b[31m\nb.png", mime: "image/png" }] }));
  expect(flat(rude)).not.toContain("\u001b");
  expect(buildCard("image.generate", ok({ kind: "image" })).kind).not.toBe("table");
  // A running job without its handle and task is not a started video.
  expect(buildCard("video.generate", ok({ kind: "video", status: "running", seconds: 5 })).kind).not.toBe("table");
});

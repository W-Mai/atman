import { afterEach, beforeEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { buildCard, chars } from "../web/tool-card.ts";
import { middleTruncate } from "../web/path-cut.ts";
import { rowsBelow } from "../web/conversation-reading.ts";
import { settleDialogFocus } from "../web/dialog-focus.ts";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

// Behaviours the browser shows and a unit test had not pinned yet (found by mutation in the fix 4 review).

test("fs.list says 'entry' for one name and 'entries' for none, several, or a cut list", () => {
  const flat = (card: unknown) => JSON.stringify(card);
  const ok = (value: unknown) => ({ failed: false, preview: JSON.stringify(value), clipped: false });
  expect(flat(buildCard("fs.list", ok(["/w/a"]), { path: "/w" }))).toContain("1 entry");
  expect(flat(buildCard("fs.list", ok(["/w/a"]), { path: "/w" }))).not.toContain("1 entries");
  expect(flat(buildCard("fs.list", ok(["/w/a", "/w/b"]), { path: "/w" }))).toContain("2 entries");
  expect(flat(buildCard("fs.list", { failed: false, preview: '["/w/a","/w/b', clipped: true }, { path: "/w" }))).toContain("1+ entries");
});

test("sending a message brings the conversation to its tail, as the terminal's submit does", () => {
  const source = read("conversation.ts");
  // After the accepted send, the line that drops the reading anchor and starts the scroll to the tail.
  const sent = source.indexOf("else await flow.submit(request);");
  expect(sent).toBeGreaterThan(0);
  expect(source.slice(sent, sent + 400)).toContain("accept(owner, original);");
  expect(source.slice(sent, sent + 400)).toContain("if (owner === draft && !closed.aborted) { readingAnchor = undefined; tail.start(); }");
});

test("↓ N new counts the text rows below the view, as the terminal's pending_below_rows does", () => {
  const pane = (scrollHeight: number, clientHeight: number, scrollTop: number) => ({ scrollHeight, clientHeight, scrollTop });
  expect(rowsBelow(pane(1000, 400, 600), 20)).toBe(0);   // at the end
  expect(rowsBelow(pane(1000, 400, 599.5), 20)).toBe(0); // within a pixel of the end
  expect(rowsBelow(pane(1000, 400, 0), 20)).toBe(30);
  expect(rowsBelow(pane(1000, 400, 590), 20)).toBe(1);   // a part of a row still counts as one
  expect(rowsBelow(pane(1000, 400, 0), 0)).toBe(0);      // no usable row height: no count
  expect(read("ConsoleComposer.svelte")).toContain("${view.rowsBelow} new");
});

test("the Approval heading's focus ring has room around the ⚑ glyph", () => {
  const css = read("ApprovalReview.svelte");
  expect(css).toMatch(/h3 \{[^}]*padding-inline: 1ch;/);
  expect(css).toContain("h3:focus-visible { outline-offset: 0; }");
});

test("queue controls are at least 27px square in px, not rem (a rem was 22px at the 13px root)", () => {
  const css = read("InboxQueue.svelte");
  expect(css).toMatch(/\.queue-actions button \{ min-inline-size: (2[7-9]|[3-9]\d)px; min-block-size: (2[7-9]|[3-9]\d)px;/);
});

test("a project path is cut in the middle, half and half, and keeps its last characters (width.rs middle_truncate)", () => {
  const path = "/private/tmp/home/Projects/atman-long";
  expect(middleTruncate(path, 100)).toBe(path);
  const cut = middleTruncate(path, 20);
  expect(chars(cut)).toBe(20);
  const [head, tail] = cut.split("…") as [string, string];
  expect(head).toBe(path.slice(0, 9));              // (20 - 1) / 2 cells for the start
  expect(tail).toBe(path.slice(path.length - 10));  // the rest for the end: the project name stays
  expect(tail.endsWith("atman-long")).toBe(true);
  expect(chars(middleTruncate("a/b/c/d/e/f/g", 11))).toBe(11);
  expect(middleTruncate("abcdef", 1)).toBe("…");
  // A wide character is never split: the cut may leave a cell empty but never overflows.
  expect(chars(middleTruncate("你好世界测试代码", 8))).toBeLessThanOrEqual(8);
  expect(middleTruncate("你好世界测试代码", 8)).toContain("…");
});

// A small DOM for settleDialogFocus: it only reads the active element, the dialog's controls and their visibility.
class FakeButton {
  focused = false;
  constructor(readonly label: string, readonly text = label) {}
  getAttribute(name: string) { return name === "aria-label" ? this.label : null; }
  get textContent() { return this.text; }
  getClientRects() { return [{}]; }
  focus() { this.focused = true; fake.active = this; }
}
class FakeInput {
  focused = false;
  getClientRects() { return [{}]; }
  focus() { this.focused = true; fake.active = this; }
}
const fake: { active: unknown } = { active: undefined };
const globals = globalThis as unknown as Record<string, unknown>;
// The fake page exists only while one of these tests runs: other test files see no `document`.
const saved = { button: globals.HTMLButtonElement, document: globals.document };
beforeEach(() => {
  globals.HTMLButtonElement = FakeButton;
  globals.document = { get activeElement() { return fake.active; } };
});
afterEach(() => {
  fake.active = undefined;
  globals.HTMLButtonElement = saved.button;
  globals.document = saved.document;
  if (saved.button === undefined) delete globals.HTMLButtonElement;
  if (saved.document === undefined) delete globals.document;
});

function dialog(close: FakeButton, field: FakeInput | undefined, other?: FakeButton) {
  const all = [close, ...(field ? [field] : []), ...(other ? [other] : [])];
  return {
    open: true,
    contains: (node: unknown) => all.includes(node as never),
    querySelectorAll: (selector: string) => selector.startsWith("input:not") ? (field ? [field] : []) : selector.startsWith("button.primary") ? [] : other ? [close, other] : [close],
  } as unknown as HTMLDialogElement;
}

test("a dialog that opened on Close moves its focus to the first field", () => {
  const close = new FakeButton("Close");
  const field = new FakeInput();
  fake.active = close;
  expect(settleDialogFocus(dialog(close, field))).toBe(true);
  expect(field.focused).toBe(true);
  expect(fake.active).toBe(field);
});

test("without a field it moves to another control, never back to Close; with only Close it reports that it could not", () => {
  const close = new FakeButton("Close dialog", "×");
  const other = new FakeButton("Save");
  fake.active = close;
  expect(settleDialogFocus(dialog(close, undefined, other))).toBe(true);
  expect(fake.active).toBe(other);
  fake.active = close;
  expect(settleDialogFocus(dialog(close, undefined))).toBe(false);
  expect(close.focused).toBe(false);
});

test("a dialog whose own code already moved the focus is left alone", () => {
  const close = new FakeButton("Close");
  const field = new FakeInput();
  const mine = new FakeInput();
  fake.active = mine;
  const dlg = dialog(close, field);
  (dlg as unknown as { contains: (n: unknown) => boolean }).contains = () => true;
  expect(settleDialogFocus(dlg)).toBe(true);
  expect(field.focused).toBe(false);
});

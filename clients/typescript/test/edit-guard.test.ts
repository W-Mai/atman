import { expect, test } from "bun:test";
import { changed, leaveChoice, saveKey, sorted } from "../web/edit-guard.ts";

const none = { ctrl: false, meta: false, alt: false };

test("a snapshot is changed only when a field value differs", () => {
  const base = { name: "a", enabled: true, tokens: undefined as number | undefined };
  expect(changed(base, { ...base })).toBe(false);
  expect(changed(base, { ...base, name: "b" })).toBe(true);
  expect(changed(base, { ...base, enabled: false })).toBe(true);
  expect(changed(base, { ...base, tokens: 3 })).toBe(true);
});

test("a set of choices compares without regard to the order they were ticked", () => {
  expect(changed({ actions: sorted(["send", "watch"]) }, { actions: sorted(["watch", "send"]) })).toBe(false);
  expect(changed({ actions: sorted(["send"]) }, { actions: sorted(["send", "watch"]) })).toBe(true);
});

test("the leave review maps s, d and Esc, and ignores chords", () => {
  expect(leaveChoice("s", none)).toBe("save");
  expect(leaveChoice("S", none)).toBe("save");
  expect(leaveChoice("d", none)).toBe("discard");
  expect(leaveChoice("Escape", none)).toBe("cancel");
  expect(leaveChoice("x", none)).toBeUndefined();
  expect(leaveChoice("s", { ...none, ctrl: true })).toBeUndefined();
});

test("Ctrl or Cmd+S submits the form once and nothing else does", () => {
  let submits = 0, prevented = 0;
  const form = { requestSubmit: () => { submits++; } } as unknown as HTMLFormElement;
  const key = (init: Partial<KeyboardEvent>) => ({ key: "s", isComposing: false, altKey: false, shiftKey: false, ctrlKey: false, metaKey: false,
    preventDefault: () => { prevented++; }, ...init }) as KeyboardEvent;
  expect(saveKey(key({ ctrlKey: true }), form)).toBe(true);
  expect(saveKey(key({ metaKey: true, key: "S" }), form)).toBe(true);
  expect(saveKey(key({}), form)).toBe(false);
  expect(saveKey(key({ ctrlKey: true, shiftKey: true }), form)).toBe(false);
  expect([submits, prevented]).toEqual([2, 2]);
});

test("switching away is held back only while a guarded page has unsaved edits", async () => {
  const { heldBack } = await import("../web/edit-guard.ts");
  // A clean page lets the caller proceed by itself: `then` is not run and nothing is held back.
  let ran = 0;
  expect(heldBack(then => then(), () => { ran++; })).toBe(false);
  expect(ran).toBe(0);
  // A dirty page keeps `then`; it runs once when the user picks Save or Discard, never before.
  let held: (() => void) | undefined;
  let repeated = 0;
  expect(heldBack(then => { held = then; }, () => { repeated++; })).toBe(true);
  expect(repeated).toBe(0);
  held!();
  expect(repeated).toBe(1);
  // The window really uses it for Session clicks and for unloading the page.
  const { readFileSync } = await import("node:fs");
  const panels = readFileSync(new URL("../web/OperatorPanels.svelte", import.meta.url), "utf8");
  expect(panels).toContain('document.addEventListener("click", switchAway, true)');
  expect(panels).toContain("onbeforeunload={unloading}");
  expect(panels).toContain("closest<HTMLElement>(SWITCH_CONTROLS)");
});

test("every rail control that replaces the conversation is on the guarded list", async () => {
  const { SWITCH_CONTROLS } = await import("../web/edit-guard.ts");
  const { readFileSync } = await import("node:fs");
  const rail = readFileSync(new URL("../web/workspace.ts", import.meta.url), "utf8");
  // The controls are built in workspace.ts with these classes and labels; the guard selector must name them.
  expect(rail).toContain('"flow-tab"');
  expect(rail).toContain('"flow-tab flow-more"');
  expect(rail).toContain('button("New Session", "New Session"');
  expect(rail).toContain("`New Session in ${project.label}`");
  for (const part of [".session-row", ".flow-tab:not(.flow-more):not([aria-pressed=\"true\"])", '[aria-label^="New Session"]', '[aria-label="Disconnect"]'])
    expect(SWITCH_CONTROLS).toContain(part);
});

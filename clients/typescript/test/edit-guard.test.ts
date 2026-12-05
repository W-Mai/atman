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

import { expect, test } from "bun:test";
import { PastedDraft } from "../web/pasted-draft.ts";

test("folds retain literal markers, Unicode, neighboring edits and original submission text", () => {
  const draft = new PastedDraft();
  const body = "😀".repeat(501);
  const marker = "[Pasted Text: 1 lines, 501 chars]";
  draft.sync(marker);
  draft.replace(marker.length, marker.length, body, true);
  expect(draft.shown).toBe(marker + marker);
  expect(draft.copy(0, draft.shown.length)).toBe(marker + body);
  draft.input("!" + draft.shown, [0, 0]);
  expect(draft.text).toBe("!" + marker + body);
  draft.replace(draft.shown.length, draft.shown.length, "a\nb\nc\nd\ne\nf", true);
  expect(draft.shown).toContain("#2");
  draft.replace(1, 1 + marker.length, "");
  expect(draft.text).toBe("!" + body + "a\nb\nc\nd\ne\nf");
  draft.expand(2);
  expect(draft.shown.startsWith("!" + body)).toBe(true);
  draft.sync(draft.text);
  expect(draft.shown).toContain("#2");
  draft.sync("new draft");
  expect(draft.lastFold).toBeUndefined();
});

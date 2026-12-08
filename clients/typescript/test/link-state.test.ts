import { expect, test } from "bun:test";
import { createLinkState, offlineLabel } from "../web/link-state.ts";
import { connectionTone } from "../web/shell-layout.ts";

const label = (text: string) => {
  const node = { textContent: text, title: "", removeAttribute(name: string) { if (name === "title") this.title = ""; } };
  return node as unknown as HTMLElement & { textContent: string; title: string };
};

test("the header reads Offline while any conversation is reconnecting and restores the label after", () => {
  const header = label("Connected");
  const link = createLinkState(header);
  const a = {}, b = {};
  link.mark(a, true);
  expect(header.textContent).toBe(offlineLabel);
  expect(header.title).toContain("Reconnecting");
  link.mark(b, true);
  link.mark(a, false);
  expect(header.textContent).toBe(offlineLabel); // b is still down
  link.mark(b, false);
  expect(header.textContent).toBe("Connected");
  expect(header.title).toBe("");
});

test("Read only comes back as Read only, and a label written by other code is never overwritten", () => {
  const header = label("Read only");
  const link = createLinkState(header);
  const a = {};
  link.mark(a, true);
  link.mark(a, false);
  expect(header.textContent).toBe("Read only");
  header.textContent = "Connecting…";
  link.mark(a, true);
  expect(header.textContent).toBe("Connecting…");
  header.textContent = "Disconnected";
  link.release(a);
  expect(header.textContent).toBe("Disconnected");
});

test("closing the conversation that was down releases the header", () => {
  const header = label("Connected");
  const link = createLinkState(header);
  const a = {};
  link.mark(a, true);
  link.release(a);
  expect(header.textContent).toBe("Connected");
});

test("Offline is a warning with the terminal's ⚠ mark, never a success", () => {
  expect(connectionTone("Offline")).toEqual({ tone: "warn", mark: "⚠" });
  expect(connectionTone("Connected").tone).toBe("ok");
});

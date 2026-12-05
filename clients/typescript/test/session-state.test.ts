import { expect, test } from "bun:test";
import { ageLabel, barHint, sessionBar } from "../web/session-state.ts";

const base = { current: false, open: false };

test("waiting beats running beats unread beats current beats open", () => {
  expect(sessionBar({ ...base, activity: "waiting", unread: "failed", current: true, open: true })).toBe("waiting");
  expect(sessionBar({ ...base, activity: "running", unread: "completed", current: true })).toBe("running");
  expect(sessionBar({ ...base, activity: "idle", unread: "completed", current: true })).toBe("completed");
  expect(sessionBar({ ...base, unread: "cancelled" })).toBe("cancelled");
  expect(sessionBar({ ...base, unread: "failed" })).toBe("failed");
  expect(sessionBar({ ...base, unread: "host_lost" })).toBe("failed");
  expect(sessionBar({ ...base, current: true, open: true })).toBe("current");
  expect(sessionBar({ ...base, open: true })).toBe("open");
  expect(sessionBar(base)).toBe("none");
});

test("hover text matches the terminal UI", () => {
  expect(barHint("running")).toBe("Running · Enter to open");
  expect(barHint("waiting")).toBe("Waiting for your answer · Enter to open");
  expect(barHint("completed")).toBe("Completed · unread · Enter to open");
  expect(barHint("cancelled")).toBe("Cancelled · unread · Enter to open");
  expect(barHint("failed")).toBe("Failed · unread · Enter to open");
  expect(barHint("open")).toBe("Open · Enter to focus");
  expect(barHint("current")).toBe("Open · Enter to focus");
  expect(barHint("none")).toBeUndefined();
});

test("age is one short token and tolerates bad input", () => {
  const now = Date.parse("2026-12-05T12:00:00Z");
  const ago = (ms: number) => new Date(now - ms).toISOString();
  expect(ageLabel(ago(10_000), now)).toBe("now");
  expect(ageLabel(ago(4 * 60_000), now)).toBe("4m");
  expect(ageLabel(ago(3 * 3_600_000), now)).toBe("3h");
  expect(ageLabel(ago(3 * 86_400_000), now)).toBe("3d");
  expect(ageLabel(ago(21 * 86_400_000), now)).toBe("3w");
  expect(ageLabel(ago(7 * 86_400_000), now)).toBe("7d");
  expect(ageLabel(ago(13 * 86_400_000), now)).toBe("13d");
  expect(ageLabel(ago(14 * 86_400_000), now)).toBe("2w");
  expect(ageLabel(undefined, now)).toBe("");
  expect(ageLabel("not a date", now)).toBe("");
  expect(ageLabel(ago(-3_600_000), now)).toBe("");
});

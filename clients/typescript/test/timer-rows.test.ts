import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { cancelNotice, counting, countdown, timerRows } from "../web/timer-rows.ts";
import type { TimerView } from "../web/timer-rows.ts";
import { HIDDEN } from "../web/tool-safe.ts";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
const now = Date.parse("2026-01-01T00:00:00Z");
const at = (seconds: number) => new Date(now + seconds * 1000).toISOString();

test("countdowns keep the terminal shapes and never cut digits", () => {
  expect(countdown(now - 5000, now)).toBe("due");
  expect(countdown(now, now)).toBe("due");
  expect(countdown(now + 1000, now)).toBe("in 0:01");
  expect(countdown(now + 999, now)).toBe("due");
  expect(countdown(now + 252_000, now)).toBe("in 4:12");
  expect(countdown(now + 7_500_000, now)).toBe("in 2h05m");
  expect(countdown(now + 93_600_000, now)).toBe("in 1d2h");
  expect(countdown(now + 400 * 86_400_000, now)).toBe("in 400d0h");
  expect(countdown(Number.NaN, now)).toBe("due");
});

test("rows carry a symbol, a word and the countdown only for a scheduled timer", () => {
  const timers: TimerView[] = [
    { id: "1", status: "scheduled", scheduled_at: at(-10), due_at: at(252), label: "deploy API_KEY=abc123" },
    { id: "2", status: "fired", scheduled_at: at(-100), due_at: at(-50), ended_at: at(-49), label: "done" },
    { id: "3", status: "cancelled", scheduled_at: at(-100), due_at: at(50), label: "closed" },
  ];
  const rows = timerRows(timers, now);
  expect(rows.map(row => [row.glyph, row.word, row.cancellable])).toEqual([["◐", "scheduled", true], ["[x]", "fired", false], ["[ ]", "cancelled", false]]);
  expect(rows[0]!.when).toBe("in 4:12");
  expect(rows[0]!.label).toBe(`deploy API_KEY=${HIDDEN}`);
  expect(rows[1]!.when).not.toBe("");
  expect(rows[2]!.when).toBe("");
  expect(counting(timers)).toBe(true);
  expect(counting(timers.slice(1))).toBe(false);
});

test("after a cancellation the notice says so only when the timer did not fire first", () => {
  const timers: TimerView[] = [
    { id: "1", status: "fired", scheduled_at: at(-10), due_at: at(-1), ended_at: at(-1), label: "a" },
    { id: "2", status: "cancelled", scheduled_at: at(-10), due_at: at(50), label: "b" },
    { id: "3", status: "scheduled", scheduled_at: at(-10), due_at: at(50), label: "c" },
  ];
  expect(cancelNotice(timers, "1")).toBe("Already fired.");
  expect(cancelNotice(timers, "2")).toBe("Cancellation acknowledged.");
  expect(cancelNotice(timers, "3")).toBe("Cancellation acknowledged.");
  expect(cancelNotice(timers, "gone")).toBe("Cancellation acknowledged.");
  expect(read("TimerList.svelte")).toContain("cancelNotice(page?.timers ?? [], id)");
});

test("the timers panel is shown with the watchers, asks twice before cancelling, and only when the daemon offers it", () => {
  const list = read("TimerList.svelte");
  expect(list).toContain("confirm = row.id");
  expect(list).toContain("if (confirm !== id || cancelling || !current()) return;");
  expect(list).toContain("{#if row.cancellable && cancelSupported}");
  expect(read("WatcherDirectory.svelte")).toContain("{#if timersSupported && (!global || owner)}");
  const workspace = read("workspace.ts");
  expect(workspace).toContain('timersSupported = available("flow.timers");');
  expect(workspace).toContain('cancelTimerSupported = timersSupported && available("flow.cancel_timer");');
  expect(workspace).toContain('terminalStopSupported = terminalsSupported && available("flow.terminal_stop");');
  // A paired device's workspace never turns them on.
  expect(read("device-workspace.ts")).not.toMatch(/flow\.timers|flow\.cancel_timer|flow\.terminal_stop/);
});

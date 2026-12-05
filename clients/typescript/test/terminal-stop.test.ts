import { expect, test } from "bun:test";
import { ARM_MS, press, stopLabel } from "../web/terminal-stop.ts";
import { readFileSync } from "node:fs";

test("the first press arms and the second within two seconds stops", () => {
  const first = press(undefined, "a", 1000);
  expect(first).toEqual({ act: "arm", armed: { task: "a", at: 1000 } });
  expect(stopLabel(first.armed, "a", 1500)).toBe("Press again to stop");
  expect(press(first.armed, "a", 1000 + ARM_MS)).toEqual({ act: "stop", armed: undefined });
});

test("the window is the terminal UI's two seconds, to the millisecond", () => {
  // `kill_arm_expired` in crates/atman-tui/src/app.rs: expired when elapsed > 2 s.
  expect(ARM_MS).toBe(2000);
  const armed = { task: "a", at: 10_000 };
  expect(press(armed, "a", 12_000).act).toBe("stop");
  expect(press(armed, "a", 12_001).act).toBe("arm");
  expect(stopLabel(armed, "a", 12_000)).toBe("Press again to stop");
  expect(stopLabel(armed, "a", 12_001)).toBe("Stop");
});

test("a late press, another terminal or a clock that went back arms again", () => {
  const armed = { task: "a", at: 1000 };
  expect(press(armed, "a", 1000 + ARM_MS + 1).act).toBe("arm");
  expect(press(armed, "b", 1100)).toEqual({ act: "arm", armed: { task: "b", at: 1100 } });
  expect(press(armed, "a", 900).act).toBe("arm");
  expect(stopLabel(armed, "a", 1000 + ARM_MS + 1)).toBe("Stop");
  expect(stopLabel(armed, "b", 1100)).toBe("Stop");
});

test("the panel offers stop only when the daemon does, for a running terminal, and has no input control", () => {
  const panel = readFileSync(new URL("../web/TerminalPanel.svelte", import.meta.url), "utf8");
  expect(panel).toContain("canStop: boolean");
  expect(panel).toContain("{#if canStop && frame && !frame.task.finished}");
  expect(panel).toContain("flow.stopTerminal(");
  // The armed state is announced, not only shown as a label and a colour.
  expect(panel).toContain('class="armed-note" role="status" aria-live="polite"');
  expect(panel).not.toMatch(/terminal_input|sendTerminal|<textarea|<input/);
});

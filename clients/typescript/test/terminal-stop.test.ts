import { expect, test } from "bun:test";
import { ARM_MS, press, stopLabel } from "../web/terminal-stop.ts";
import { readFileSync } from "node:fs";

test("the first press arms and the second within five seconds stops", () => {
  const first = press(undefined, "a", 1000);
  expect(first).toEqual({ act: "arm", armed: { task: "a", at: 1000 } });
  expect(stopLabel(first.armed, "a", 1500)).toBe("Press again to stop");
  expect(press(first.armed, "a", 1000 + ARM_MS)).toEqual({ act: "stop", armed: undefined });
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
  expect(panel).not.toMatch(/terminal_input|sendTerminal|<textarea|<input/);
});

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { connectionTone, panelBreakpoint, railBreakpoint, shellLayout } from "../web/shell-layout.ts";

const css = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

test("120 and 80 terminal columns are the panel and rail breakpoints", () => {
  expect(panelBreakpoint).toBe(936);
  expect(railBreakpoint).toBe(624);
});

test("layout follows the width", () => {
  expect(shellLayout(1400)).toEqual({ panel: "docked", rail: "docked" });
  expect(shellLayout(936)).toEqual({ panel: "docked", rail: "docked" });
  expect(shellLayout(935)).toEqual({ panel: "tabs", rail: "docked" });
  expect(shellLayout(624)).toEqual({ panel: "tabs", rail: "docked" });
  expect(shellLayout(623)).toEqual({ panel: "tabs", rail: "drawer" });
});

test("the style sheets use the same breakpoints as the script", () => {
  const widths = new Set<string>();
  for (const file of ["app.css", "shell.css"]) {
    for (const match of css(file).matchAll(/@media \((?:min-)?width(?: < |: )(\d+)px\)/g)) widths.add(match[1]!);
  }
  expect([...widths].sort()).toEqual([String(railBreakpoint), String(panelBreakpoint)].sort());
  // A breakpoint in rem would pass the check above unseen; the only one allowed is the narrow-phone tweak.
  const rem = new Set<string>();
  for (const file of ["app.css", "shell.css"]) {
    for (const match of css(file).matchAll(/@media \((?:min-)?width(?: < |: )([\d.]+rem)\)/g)) rem.add(match[1]!);
  }
  expect([...rem]).toEqual(["29rem"]);
});

test("connection text maps to a tone and a text mark", () => {
  expect(connectionTone("Connected")).toEqual({ tone: "ok", mark: "[x]" });
  expect(connectionTone("Disconnected")).toEqual({ tone: "bad", mark: "[ ]" });
  expect(connectionTone("Connecting…")).toEqual({ tone: "warn", mark: "◐" });
  expect(connectionTone("Read only")).toEqual({ tone: "warn", mark: "◐" });
});

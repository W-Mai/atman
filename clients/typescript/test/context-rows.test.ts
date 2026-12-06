import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { cacheParts, contextRows, formatCount, windowParts } from "../web/context-rows.ts";

const text = (parts: readonly { text: string }[]) => parts.map(part => part.text).join("");

test("counts read like the terminal's format_count", () => {
  expect([0, 9_999, 10_000, 34_119, 99_999, 100_000, 1_024_000, 1_600_000_000].map(formatCount))
    .toEqual(["0", "9999", "10.0K", "34.1K", "100.0K", "100K", "1.02M", "1.60G"]);
});

test("the window row is tokens / budget, a six-cell bar and the percent, coloured by level", () => {
  expect(text(windowParts(34_119, 1_024_000))).toBe("34.1K / 1.02M ▱▱▱▱▱▱ 3%");
  expect(text(windowParts(512_000, 1_024_000))).toBe("512K / 1.02M ▰▰▰▱▱▱ 50%");
  const tone = (used: number) => windowParts(used, 100).at(-1)!.tone;
  expect([tone(79), tone(80), tone(95), tone(101)]).toEqual(["ok", "warn", "bad", "bad"]);
  expect(text(windowParts(150, 100)).endsWith("100%+")).toBe(true);
  expect(text(windowParts(null, null))).toBe("—");
  expect(text(windowParts(5, 0))).toBe("5");
});

test("the cache row shows the hit rate of the input, then read and write", () => {
  expect(text(cacheParts(39_296, 0, 67_961))).toBe("57% · read 39.3K");
  expect(text(cacheParts(900, 40, 1000))).toBe("90% · read 900 · write 40");
  expect(cacheParts(900, 0, 1000)[0]!.tone).toBe("ok");
  expect(cacheParts(700, 0, 1000)[0]!.tone).toBe("warn");
  expect(cacheParts(100, 0, 1000)[0]!.tone).toBe("bad");
  expect(cacheParts(5, 0, 0)[0]!.tone).toBe("dim");
  expect(text(cacheParts(0, 0, 10))).toBe("—");
});

test("the rows have the terminal's keys in its order", () => {
  const rows = contextRows({ cache_read: 0, cache_write: 0, memory_recent_count: 12, tokens_in: 67_961, tokens_out: 254,
    model: { text: "minimax/MiniMax-M4", truncated: false }, window_tokens: 34_119, window_budget: 1_024_000,
    last_ttft_ms: 1942, last_tokens_per_sec: 44.9 });
  expect(rows.map(row => row.key)).toEqual(["model", "window", "main", "cache", "last", "memory"]);
  expect(rows.map(row => text(row.parts))).toEqual([
    "minimax/MiniMax-M4", "34.1K / 1.02M ▱▱▱▱▱▱ 3%", "↑68.0K · ↓254", "—", "ttft 1942ms · 45 tok/s", "recent×12",
  ]);
});

test("a Context value never wraps, and the panel uses the terminal's section marks", () => {
  const css = readFileSync(new URL("../web/OverviewPanel.svelte", import.meta.url), "utf8");
  expect(css).toMatch(/\.context-metrics dd \{[^}]*white-space: nowrap;/);
  expect(css).toContain('.overview-section[open] > summary::before { content: "⌄"; }');
  expect(css).toContain('content: "›"');
});

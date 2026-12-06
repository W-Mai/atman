/**
 * The Context rows of the right panel, a port of the terminal sidebar's Context section
 * (crates/atman-tui/src/sidebar.rs: context_rows, window_parts, cache_parts, window_tone, cache_tone) and of
 * `format_count` (crates/atman-runtime/src/humanize.rs). Same keys, order, separators, bar and cut-offs.
 */
import type { Dtos } from "../src/index.ts";

export type Tone = "value" | "dim" | "ok" | "warn" | "bad";
export type Part = Readonly<{ text: string; tone: Tone; bar?: true }>;
export type ContextRow = Readonly<{ key: string; parts: readonly Part[] }>;

/** Cells in the window usage bar. */
export const windowBarCells = 6;

export function formatCount(n: number): string {
  if (n < 10_000) return String(Math.trunc(n));
  const [value, unit] = n >= 1e9 ? [n / 1e9, "G"] : n >= 1e6 ? [n / 1e6, "M"] : [n / 1e3, "K"];
  return (value! >= 100 ? value!.toFixed(0) : value! >= 10 ? value!.toFixed(1) : value!.toFixed(2)) + unit;
}

/** Below 80% ok, 80% and above warn, 95% and above bad. */
export const windowTone = (percent: number): Tone => percent >= 95 ? "bad" : percent >= 80 ? "warn" : "ok";
/** 90% and above ok, 70% and above warn, lower bad. */
export const cacheTone = (percent: number): Tone => percent >= 90 ? "ok" : percent >= 70 ? "warn" : "bad";

const dim = (text: string): Part => ({ text, tone: "dim" });
const value = (text: string): Part => ({ text, tone: "value" });
const dot = dim(" · ");

export function windowParts(tokens: number | null | undefined, budget: number | null | undefined): Part[] {
  const used = tokens ?? 0, total = budget ?? 0;
  if (total === 0 && used === 0) return [dim("—")];
  if (total === 0) return [value(formatCount(used))];
  const raw = used / total * 100;
  const tone: Tone = raw > 100 ? "bad" : windowTone(raw);
  const filled = Math.min(windowBarCells, Math.round(Math.min(raw, 100) * windowBarCells / 100));
  return [
    value(formatCount(used)), dim(" / "), value(formatCount(total)), value(" "),
    { text: "▰".repeat(filled), tone, bar: true }, { text: "▱".repeat(windowBarCells - filled), tone: "dim", bar: true },
    { text: " ", tone: "value", bar: true },
    { text: raw > 100 ? "100%+" : `${Math.trunc(raw)}%`, tone },
  ];
}

export function cacheParts(read: number, write: number, tokensIn: number): Part[] {
  if (read === 0 && write === 0) return [dim("—")];
  // Without input tokens the rate is unknown, so it is not coloured as a bad one.
  const rate = tokensIn > 0 ? Math.trunc(read / tokensIn * 100) : 0;
  return [
    { text: `${rate}%`, tone: tokensIn > 0 ? cacheTone(rate) : "dim" },
    dot, dim("read "), value(formatCount(read)),
    ...(write > 0 ? [dot, dim("write "), value(formatCount(write))] : []),
  ];
}

export function contextRows(context: Dtos["OverviewContext"]): ContextRow[] {
  const model = context.model?.text;
  return [
    { key: "model", parts: [model ? value(model) : dim("—")] },
    { key: "window", parts: windowParts(context.window_tokens, context.window_budget) },
    { key: "main", parts: [dim("↑"), value(formatCount(context.tokens_in)), dot, dim("↓"), value(formatCount(context.tokens_out))] },
    { key: "cache", parts: cacheParts(context.cache_read, context.cache_write, context.tokens_in) },
    { key: "last", parts: [
      dim("ttft "), context.last_ttft_ms ? value(`${context.last_ttft_ms}ms`) : dim("—"), dot,
      value(String(Math.round(context.last_tokens_per_sec ?? 0))), dim(" tok/s"),
    ] },
    { key: "memory", parts: [value(`recent×${context.memory_recent_count}`)] },
  ];
}

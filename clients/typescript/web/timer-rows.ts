/**
 * Rows for the timers of a Flow. The daemon sends the order (scheduled by due time, then finished ones
 * with the latest end first), already masked and cut by the daemon; the page adds the countdown and
 * the symbol, and runs `redact` over the label only as a guard for the simplest shapes. Countdown shapes follow `countdown` in crates/atman-tui/src/timers.rs.
 */
import { redact } from "./tool-safe.ts";

export interface TimerView {
  readonly id: string;
  readonly status: "scheduled" | "fired" | "cancelled";
  readonly scheduled_at: string;
  readonly due_at: string;
  readonly ended_at?: string | null;
  readonly label: string;
}

export interface TimerRow {
  readonly id: string;
  readonly status: TimerView["status"];
  readonly glyph: string;
  readonly word: string;
  readonly label: string;
  /** "in 4:12" while scheduled, the end time otherwise. */
  readonly when: string;
  readonly cancellable: boolean;
}

/** Fixed-shape text that never truncates digits: due, in m:ss, in HhMMm, in DdHh. */
export function countdown(due: number, now: number): string {
  const seconds = Math.floor((due - now) / 1000);
  if (!(seconds > 0)) return "due";
  if (seconds < 3600) return `in ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  if (seconds < 86_400) return `in ${Math.floor(seconds / 3600)}h${String(Math.floor((seconds % 3600) / 60)).padStart(2, "0")}m`;
  return `in ${Math.floor(seconds / 86_400)}d${Math.floor((seconds % 86_400) / 3600)}h`;
}

const SYMBOL = { scheduled: ["◐", "scheduled"], fired: ["[x]", "fired"], cancelled: ["[ ]", "cancelled"] } as const;

export function timerRows(timers: readonly TimerView[], now: number): readonly TimerRow[] {
  return timers.map(timer => {
    const [glyph, word] = SYMBOL[timer.status];
    const ended = timer.ended_at ? Date.parse(timer.ended_at) : NaN;
    return {
      id: timer.id,
      status: timer.status,
      glyph,
      word,
      label: redact(timer.label),
      when: timer.status === "scheduled" ? countdown(Date.parse(timer.due_at), now)
        : Number.isNaN(ended) ? "" : new Date(ended).toLocaleTimeString([], { hour12: false }),
      cancellable: timer.status === "scheduled",
    };
  });
}

/**
 * What to say after a cancellation was acknowledged and the list was read again. A timer that fired
 * a moment before the request is cancelled in no sense: the daemon acknowledges it, the row says fired.
 */
export function cancelNotice(timers: readonly TimerView[], id: string): string {
  return timers.find(timer => timer.id === id)?.status === "fired" ? "Already fired." : "Cancellation acknowledged.";
}

/** True while any timer counts down: only then does the page need a clock tick. */
export const counting = (timers: readonly TimerView[]): boolean => timers.some(timer => timer.status === "scheduled");

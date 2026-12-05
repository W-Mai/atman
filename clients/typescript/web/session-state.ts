/** Session bar in the left rail. Same priority and wording as `SessionMarker` in crates/atman-tui/src/project_sidebar.rs. */
export type Activity = "running" | "waiting" | "idle";
export type Unread = "completed" | "cancelled" | "failed" | "host_lost";
export type Bar = "running" | "waiting" | "completed" | "cancelled" | "failed" | "current" | "open" | "none";

export function sessionBar(row: { activity?: string | undefined; unread?: string | undefined; current: boolean; open: boolean }): Bar {
  if (row.activity === "waiting") return "waiting";
  if (row.activity === "running") return "running";
  if (row.unread === "completed") return "completed";
  if (row.unread === "cancelled") return "cancelled";
  if (row.unread === "failed" || row.unread === "host_lost") return "failed";
  if (row.current) return "current";
  return row.open ? "open" : "none";
}

const hints: Record<Bar, string | undefined> = {
  running: "Running · Enter to open",
  waiting: "Waiting for your answer · Enter to open",
  completed: "Completed · unread · Enter to open",
  cancelled: "Cancelled · unread · Enter to open",
  failed: "Failed · unread · Enter to open",
  current: "Open · Enter to focus",
  open: "Open · Enter to focus",
  none: undefined,
};

export function barHint(bar: Bar): string | undefined {
  return hints[bar];
}

/** Time since an update as one short token: now, 4m, 1h, 3d, 2w. Unknown or future dates give "". */
export function ageLabel(updatedAt: string | null | undefined, now: number): string {
  if (!updatedAt) return "";
  const then = Date.parse(updatedAt);
  if (Number.isNaN(then) || then > now + 60_000) return "";
  const seconds = Math.max(0, Math.floor((now - then) / 1000));
  if (seconds < 60) return "now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  return days < 14 ? `${days}d` : `${Math.floor(days / 7)}w`;
}

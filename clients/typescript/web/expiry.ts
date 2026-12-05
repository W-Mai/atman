/** Expiry presets for a watcher, so nobody has to type an RFC 3339 timestamp. */
export const expiryPresets = [
  { label: "No expiry", ms: 0 },
  { label: "1 hour", ms: 3_600_000 },
  { label: "24 hours", ms: 86_400_000 },
  { label: "7 days", ms: 604_800_000 },
] as const;

/** RFC 3339 time `ms` after `now`; empty text (no expiry) for zero. */
export function expiryAfter(ms: number, now: Date = new Date()): string {
  return ms > 0 ? new Date(now.getTime() + ms).toISOString() : "";
}

/** Which preset an existing value was made from is unknowable, so only an empty value maps to one. */
export function presetFor(value: string): (typeof expiryPresets)[number] | undefined {
  return value.trim() === "" ? expiryPresets[0] : undefined;
}

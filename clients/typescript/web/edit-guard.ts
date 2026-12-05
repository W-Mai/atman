/**
 * Unsaved-edit guard shared by every editor page.
 * A page takes a snapshot of its fields when the editor opens and compares it with a fresh snapshot
 * before it closes, goes back or switches tab. Snapshots are plain objects built by the same function,
 * so key order is the same and a JSON comparison is exact.
 */
export function changed(before: unknown, after: unknown): boolean {
  return JSON.stringify(before) !== JSON.stringify(after);
}

/** Order-free comparison for a set of choices such as permission checkboxes. */
export function sorted<T extends string>(values: readonly T[]): T[] {
  return [...values].sort();
}

/** Ctrl/Cmd+S in an editor form runs the same submit handler as the Save button. */
export function saveKey(event: KeyboardEvent, form: HTMLFormElement | null | undefined): boolean {
  if (event.isComposing || event.altKey || event.shiftKey || !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "s") return false;
  event.preventDefault();
  form?.requestSubmit();
  return true;
}

/** Svelte action: `<form use:saveShortcut>` gives the form Ctrl/Cmd+S. */
export function saveShortcut(form: HTMLFormElement): { destroy(): void } {
  const run = (event: KeyboardEvent) => { saveKey(event, form); };
  form.addEventListener("keydown", run);
  return { destroy: () => form.removeEventListener("keydown", run) };
}

/**
 * Asks a guarded page to run `then` after the unsaved-edit check. Returns true when the page held `then`
 * back to ask the user (it runs later if the user chooses Save or Discard), and false when there was
 * nothing to lose and the page did not ask, in which case `then` is not run and the caller proceeds itself.
 */
export function heldBack(leave: (then: () => void) => void, then: () => void): boolean {
  let now = true;
  let immediate = false;
  leave(() => { if (now) immediate = true; else then(); });
  now = false;
  return !immediate;
}

/** The three answers of the leave review, with the key that picks each one. */
export const leaveKeys = { s: "save", d: "discard", Escape: "cancel" } as const;
export type LeaveChoice = (typeof leaveKeys)[keyof typeof leaveKeys];

export function leaveChoice(key: string, modifiers: { ctrl: boolean; meta: boolean; alt: boolean }): LeaveChoice | undefined {
  if (modifiers.ctrl || modifiers.meta || modifiers.alt) return undefined;
  return (leaveKeys as Record<string, LeaveChoice>)[key.length === 1 ? key.toLowerCase() : key];
}

/**
 * Rail controls that replace the open conversation (and so close its panels): another Session, another Flow
 * tab of the same Session, a new Session, and Disconnect. A click on one of them asks about unsaved edits first.
 * shortcut: a list of the controls built in workspace.ts, so a new switch control must be added here;
 * the palette and keyboard shortcuts that switch Session are not covered yet.
 */
export const SWITCH_CONTROLS = '.session-row:not([aria-current="true"]), .flow-tab:not(.flow-more):not([aria-pressed="true"]), [aria-label^="New Session"], [aria-label="Disconnect"]';

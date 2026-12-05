/** Index of the row to focus after an arrow, Home or End key; undefined when the key is not a list key. */
export function nextRow(key: string, current: number, count: number): number | undefined {
  if (count <= 0) return undefined;
  const target = key === "Home" ? 0 : key === "End" ? count - 1 : key === "ArrowDown" ? current + 1 : key === "ArrowUp" ? current - 1 : undefined;
  return target === undefined ? undefined : Math.max(0, Math.min(count - 1, target));
}

/** Arrow-key movement between the buttons of a list. Pass a number to focus that row directly. */
export function stepFocus(list: HTMLElement | undefined, event: KeyboardEvent | number): void {
  if (!list) return;
  const rows = [...list.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
  if (typeof event === "number") { rows[event]?.focus(); return; }
  if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
  const index = nextRow(event.key, rows.indexOf(document.activeElement as HTMLButtonElement), rows.length);
  if (index === undefined) return;
  event.preventDefault();
  rows[index]?.focus();
}

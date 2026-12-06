/**
 * A dialog opens on its first field, never on Close. `showModal()` focuses the first focusable element, which in
 * these dialogs is the × in the heading, so typing did nothing until a click. The terminal's forms start on their
 * first field (form_modal.rs). A dialog whose own code already moved the focus is left alone.
 */
const fields = "input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=file]):not(:disabled):not([readonly]), textarea:not(:disabled):not([readonly]), select:not(:disabled)";
const actions = "button.primary:not(:disabled), button[type=submit]:not(:disabled)";

const isClose = (node: Element): boolean =>
  node instanceof HTMLButtonElement && (/^close\b/i.test(node.getAttribute("aria-label") ?? "") || node.textContent?.trim() === "×");

const others = "button:not(:disabled), summary, a[href], [tabindex]:not([tabindex='-1'])";

/** Moves the focus off Close; true once it is somewhere else (or the dialog is gone). */
export function settleDialogFocus(dialog: HTMLDialogElement): boolean {
  const active = document.activeElement;
  if (!dialog.open || !active || !dialog.contains(active) || !isClose(active)) return true;
  const visible = (node: HTMLElement) => node.getClientRects().length > 0;
  const first = [...dialog.querySelectorAll<HTMLElement>(fields)].find(visible) ??
    [...dialog.querySelectorAll<HTMLElement>(actions)].find(visible) ??
    [...dialog.querySelectorAll<HTMLElement>(others)].find(node => visible(node) && !isClose(node));
  if (!first) return false;
  first.focus({ preventScroll: true });
  return true;
}

/** Watch every dialog of the page; returns the function that stops it. */
export function installDialogFocus(): () => void {
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      const target = record.target;
      if (!(target instanceof HTMLDialogElement) || !target.open) continue;
      // A dialog may fill in after it opens (a panel that loads): look again a few times before giving up.
      for (const delay of [0, 120, 400, 900]) setTimeout(() => settleDialogFocus(target), delay);
    }
  });
  observer.observe(document.body, { subtree: true, attributes: true, attributeFilter: ["open"] });
  return () => observer.disconnect();
}

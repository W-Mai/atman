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
  const keepers = new WeakMap<HTMLDialogElement, () => void>();
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      const target = record.target;
      if (!(target instanceof HTMLDialogElement)) continue;
      if (!target.open) { keepers.get(target)?.(); keepers.delete(target); continue; }
      if (!keepers.has(target)) keepers.set(target, keepDialogFocus(target));
      // A dialog may fill in after it opens (a panel that loads): look again a few times before giving up.
      for (const delay of [0, 120, 400, 900]) setTimeout(() => settleDialogFocus(target), delay);
    }
  });
  observer.observe(document.body, { subtree: true, attributes: true, attributeFilter: ["open"] });
  const stopShell = keepPageFocus(document.body);
  return () => { observer.disconnect(); stopShell(); };
}

/**
 * The same keeping for the page itself (rail, header, panes, composer). Controls there are often drawn again with the
 * same aria-label (the Sort tabs), or disabled while they work (Refresh conversation): the focus goes back to the control
 * with that name once it is there and usable. Dialogs have their own keeper above.
 */
export function keepPageFocus(root: HTMLElement): () => void {
  let held = false;
  let last: HTMLElement | undefined;
  let name: string | undefined;
  const dead = (node: Element | null) => !node || node === document.body;
  const focusin = (event: FocusEvent) => {
    const target = event.target;
    if (!(target instanceof HTMLElement) || target.closest("dialog")) { held = false; return; }
    last = target; name = target.getAttribute("aria-label") ?? undefined; held = true;
  };
  const focusout = (event: FocusEvent) => {
    const target = event.target;
    if (!(target instanceof HTMLElement) || event.relatedTarget) return;
    queueMicrotask(() => { if (target.isConnected && !(target as HTMLButtonElement).disabled) held = false; });
  };
  const usable = (node: HTMLElement) => !(node as HTMLButtonElement).disabled && shown(node) && !node.closest("[inert], [hidden]");
  const rescue = () => {
    if (!held || !dead(document.activeElement) || document.querySelector("dialog:modal")) return;
    if (last?.isConnected) { if (usable(last)) last.focus({ preventScroll: true }); return; }
    if (!name) return;
    const match = [...root.querySelectorAll<HTMLElement>("[aria-label]")].find(node => node.getAttribute("aria-label") === name && usable(node));
    if (match) match.focus({ preventScroll: true });
  };
  root.addEventListener("focusin", focusin);
  root.addEventListener("focusout", focusout);
  const observer = new MutationObserver(rescue);
  observer.observe(root, { subtree: true, childList: true, attributes: true, attributeFilter: ["disabled", "hidden", "inert"] });
  return () => { observer.disconnect(); root.removeEventListener("focusin", focusin); root.removeEventListener("focusout", focusout); };
}

const shown = (node: HTMLElement) => node.getClientRects().length > 0;

/**
 * Keeps the keyboard where it was while a window is open. A control that disables itself while it works (Refresh) or
 * that leaves the page (a form's Cancel) drops the focus to the page, and the next Tab starts again at the top.
 * Once the control is usable again focus returns to it; if it is gone, to the first control that is not Close.
 * Focus the user moved elsewhere on purpose (another control, the message box) is left alone.
 */
export function keepDialogFocus(dialog: HTMLDialogElement): () => void {
  let held = false;
  let last: HTMLElement | undefined;
  const dead = (node: Element | null) => !node || node === document.body ||
    (dialog.contains(node) && (node as HTMLButtonElement).disabled === true);
  const focusin = (event: FocusEvent) => { if (event.target instanceof HTMLElement) { last = event.target; held = true; } };
  const focusout = (event: FocusEvent) => {
    const target = event.target;
    if (!(target instanceof HTMLElement) || event.relatedTarget) return;
    // Removing a focused control reports a blur while it is leaving; once the update has settled, a control that is still
    // there and usable means the user's own move (a click on empty page), a removed or disabled one does not.
    queueMicrotask(() => { if (target.isConnected && !(target as HTMLButtonElement).disabled) held = false; });
  };
  const rescue = () => {
    if (!held || !dialog.open || !dead(document.activeElement)) return;
    if (last?.isConnected && dialog.contains(last)) {
      if ((last as HTMLButtonElement).disabled) return;
      last.focus({ preventScroll: true });
      return;
    }
    const first = [...dialog.querySelectorAll<HTMLElement>(fields)].find(shown) ??
      [...dialog.querySelectorAll<HTMLElement>(actions)].find(shown) ??
      [...dialog.querySelectorAll<HTMLElement>(others)].find(node => shown(node) && !isClose(node));
    first?.focus({ preventScroll: true });
  };
  // Focus that lands anywhere outside this window is the user's own move (another window, the message box): let go,
  // so a later blur to the page body is not pulled back into the window.
  const elsewhere = (event: FocusEvent) => { if (event.target instanceof Node && !dialog.contains(event.target)) held = false; };
  dialog.addEventListener("focusin", focusin);
  dialog.addEventListener("focusout", focusout);
  document.addEventListener("focusin", elsewhere);
  const observer = new MutationObserver(rescue);
  observer.observe(dialog, { subtree: true, childList: true, attributes: true, attributeFilter: ["disabled", "hidden"] });
  return () => {
    observer.disconnect();
    dialog.removeEventListener("focusin", focusin);
    dialog.removeEventListener("focusout", focusout);
    document.removeEventListener("focusin", elsewhere);
  };
}

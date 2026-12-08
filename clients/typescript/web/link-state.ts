/**
 * The header's connection text must not say "Connected" while the daemon cannot be reached. The terminal shows
 * `⚠ Disconnected` in the warning colour once its view loses the source (status.rs HeaderState::Disconnected, :88).
 * Here each open conversation reports whether its live observation is reconnecting, or has stopped for good; while any
 * does, the header reads "Offline", and the label it replaced comes back once all of them are live again. A label some
 * other code wrote in the meantime (Connecting…, Disconnected) is never overwritten.
 */
export const offlineLabel = "Offline";
export const offlineHint = "The daemon cannot be reached. Reconnecting automatically; the draft is kept.";
/** A stopped observation does not retry by itself, so its hint must not promise a reconnect. */
export const stoppedHint = "The daemon cannot be reached and live updates have stopped. Refresh to try again; the draft is kept.";

/** "reconnecting" retries on its own; "stopped" waits for the user; false is live. */
export type LinkDown = false | "reconnecting" | "stopped";
export type LinkState = { mark(owner: object, down: LinkDown): void; release(owner: object): void };

export function createLinkState(label: HTMLElement): LinkState {
  const offline = new Map<object, "reconnecting" | "stopped">();
  let restore: string | undefined;
  const hint = () => ([...offline.values()].includes("reconnecting") ? offlineHint : stoppedHint);
  const paint = () => {
    const text = label.textContent ?? "";
    if (offline.size) {
      if (text === offlineLabel) { label.title = hint(); return; }
      if (text !== "Connected" && text !== "Read only") return;
      restore = text;
      label.textContent = offlineLabel;
      label.title = hint();
    } else if (text === offlineLabel) {
      label.textContent = restore ?? "Connected";
      label.removeAttribute("title");
      restore = undefined;
    } else {
      restore = undefined;
      label.removeAttribute("title");
    }
  };
  return {
    mark(owner, down) {
      if (down) offline.set(owner, down); else offline.delete(owner);
      paint();
    },
    release(owner) {
      offline.delete(owner);
      paint();
    },
  };
}

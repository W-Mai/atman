/**
 * The header's connection text must not say "Connected" while the daemon cannot be reached. The terminal shows
 * `⚠ Disconnected` in the warning colour once its view loses the source (status.rs HeaderState::Disconnected, :88).
 * Here each open conversation reports whether its live observation is reconnecting; while any does, the header reads
 * "Offline", and the label it replaced comes back once all of them are live again. A label some other code wrote in the
 * meantime (Connecting…, Disconnected) is never overwritten.
 */
export const offlineLabel = "Offline";
export const offlineHint = "The daemon cannot be reached. Reconnecting automatically; the draft is kept.";

export type LinkState = { mark(owner: object, offline: boolean): void; release(owner: object): void };

export function createLinkState(label: HTMLElement): LinkState {
  const offline = new Set<object>();
  let restore: string | undefined;
  const paint = () => {
    const text = label.textContent ?? "";
    if (offline.size) {
      if (text === offlineLabel) return;
      if (text !== "Connected" && text !== "Read only") return;
      restore = text;
      label.textContent = offlineLabel;
      label.title = offlineHint;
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
      if (down) offline.add(owner); else offline.delete(owner);
      paint();
    },
    release(owner) {
      offline.delete(owner);
      paint();
    },
  };
}

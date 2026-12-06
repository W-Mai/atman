import type { Dtos } from "../src/index.ts";

export function atTranscriptEnd(pane: HTMLElement): boolean {
  return pane.scrollHeight - pane.clientHeight - pane.scrollTop <= 1;
}

/**
 * How many text rows lie below the visible part of the pane: the `N` of the terminal's `↓ N new`
 * (render/composer.rs:808, App::pending_below_rows). A row is one line of the pane's text.
 */
export function rowsBelow(pane: Pick<HTMLElement, "scrollHeight" | "clientHeight" | "scrollTop">, rowPx: number): number {
  const below = pane.scrollHeight - pane.clientHeight - pane.scrollTop;
  return below <= 1 || !(rowPx > 0) ? 0 : Math.ceil(below / rowPx);
}

/** The line height of the pane in px; the page's own 20px row when the style says `normal`. */
export const paneRowPx = (pane: HTMLElement): number => parseFloat(getComputedStyle(pane).lineHeight) || 20;

/** Native animate_to_tail solves against the current document extent on every frame. */
export function tailScroll(pane: HTMLElement, signal: AbortSignal, settled: () => void) {
  let frame = 0;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  function cancel() {
    cancelAnimationFrame(frame);
    frame = 0;
    reduced.removeEventListener("change", finish);
    document.removeEventListener("visibilitychange", finish);
  }
  function finish() {
    cancel();
    if (pane.clientHeight) {
      pane.scrollTop = pane.scrollHeight;
      settled();
    }
  }
  signal.addEventListener("abort", cancel, {once:true});
  return {
    get running() { return frame !== 0; },
    cancel,
    start() {
      if (frame || signal.aborted || !pane.clientHeight) return;
      if (atTranscriptEnd(pane) || reduced.matches || document.hidden) { finish(); return; }
      const from = pane.scrollTop;
      const started = performance.now();
      function advance(now: number) {
        if (!pane.clientHeight) { cancel(); return; }
        const elapsed = Math.max(0, now - started);
        if (elapsed >= 300) { finish(); return; }
        const end = pane.scrollHeight - pane.clientHeight;
        const t = 28 * elapsed / 1000;
        pane.scrollTop = end - Math.max(0, end - from) * (1 + t) * Math.exp(-t);
        frame = requestAnimationFrame(advance);
      }
      reduced.addEventListener("change", finish);
      document.addEventListener("visibilitychange", finish);
      frame = requestAnimationFrame(advance);
    },
  };
}

export function visibleInPane(node: HTMLElement, pane: HTMLElement): boolean {
  const row = node.getBoundingClientRect();
  const viewport = pane.getBoundingClientRect();
  return row.bottom > viewport.top && row.top < viewport.bottom;
}

type WorkOverride = { folded: boolean; open: boolean };
export type WorkOverrides = ReadonlyMap<string, WorkOverride>;
export type ReadingPosition = {
  anchor?: { key: string; offset: number };
  work: WorkOverrides;
};

const archiveKey = "atman.web.reading.v1";
const maxViews = 24;
export const maxWorkOverrides = 32;
type Stored = { key: string; anchor?: ReadingPosition["anchor"]; work: [string, WorkOverride][] };

export class ConversationReading {
  constructor(private readonly storage: Storage | undefined) {}

  private entries(): Stored[] {
    try {
      const raw = this.storage?.getItem(archiveKey);
      if (!raw || raw.length > 512 * 1024) return [];
      const entries: Stored[] = JSON.parse(raw);
      return Array.isArray(entries) ? entries.filter(entry => typeof entry?.key === "string").slice(-maxViews) : [];
    } catch {
      return [];
    }
  }

  private key(scope: string, { flow, head, source }: Dtos["ConversationPage"]): string {
    return JSON.stringify([scope, flow.session_id, flow.instance_id, source.cursor.journal_id, head.branch, head.version]);
  }

  read(scope: string, page: Dtos["ConversationPage"]): ReadingPosition | undefined {
    const entry = this.entries().find(({ key }) => key === this.key(scope, page));
    if (!entry) return;
    const anchor = entry.anchor;
    const work = new Map<string, WorkOverride>();
    if (Array.isArray(entry.work)) {
      for (const pair of entry.work.slice(-maxWorkOverrides)) {
        if (Array.isArray(pair) && typeof pair[0] === "string" && pair[0].length <= 512 &&
          typeof pair[1]?.folded === "boolean" && typeof pair[1]?.open === "boolean") {
          work.set(pair[0], pair[1]);
        }
      }
    }
    return {
      ...(typeof anchor?.key === "string" && anchor.key.length <= 512 && Number.isFinite(anchor.offset) ? { anchor } : {}),
      work,
    };
  }

  save(scope: string, page: Dtos["ConversationPage"], position: ReadingPosition): void {
    if (!this.storage) return;
    const key = this.key(scope, page);
    const entries = this.entries().filter(entry => entry.key !== key);
    if (position.anchor || position.work.size > 0) entries.push({ key, ...position, work: [...position.work] });
    let raw = JSON.stringify(entries.slice(-maxViews));
    while (raw.length > 512 * 1024 && entries.length > 1) {
      entries.shift();
      raw = JSON.stringify(entries.slice(-maxViews));
    }
    try {
      if (entries.length) this.storage.setItem(archiveKey, raw);
      else this.storage.removeItem(archiveKey);
    } catch {
      // Storage can be unavailable even when the conversation is usable.
    }
  }
}

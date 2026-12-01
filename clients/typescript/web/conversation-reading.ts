import type { Dtos } from "../src/index.ts";

export function atTranscriptEnd(pane: HTMLElement): boolean {
  return pane.scrollHeight - pane.clientHeight - pane.scrollTop <= 1;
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

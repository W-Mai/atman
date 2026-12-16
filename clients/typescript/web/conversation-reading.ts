import type { Dtos } from "../src/index.ts";

/** Sub-pixel tolerance absorbing Retina / fractional DPI scrollHeight rounding without false tail-detach. */
export const END_TOLERANCE_PX = 2;

export type ScrollMetrics = Pick<HTMLElement, "scrollHeight" | "clientHeight" | "scrollTop">;

export function maxScrollTop(pane: Pick<HTMLElement, "scrollHeight" | "clientHeight">): number {
  return Math.max(0, pane.scrollHeight - pane.clientHeight);
}

/** Clamp native rubber-band / elastic overscroll coordinates into the real document extent [0, maxScrollTop]. */
export function clampedScrollTop(pane: ScrollMetrics): number {
  return Math.max(0, Math.min(pane.scrollTop, maxScrollTop(pane)));
}

/** True while the platform compositor is holding the scroll container in top (< 0) or bottom (> max) elastic bounce. */
export function isElasticOverscrolling(pane: ScrollMetrics): boolean {
  return pane.scrollTop < -0.5 || pane.scrollTop > maxScrollTop(pane) + 0.5;
}

export function atTranscriptEnd(pane: ScrollMetrics): boolean {
  return maxScrollTop(pane) - clampedScrollTop(pane) <= END_TOLERANCE_PX;
}

/**
 * How many text rows lie below the visible part of the pane: the `N` of the terminal's `↓ N new`
 * (render/composer.rs:808, App::pending_below_rows). A row is one line of the pane's text.
 */
export function rowsBelow(pane: ScrollMetrics, rowPx: number): number {
  const below = maxScrollTop(pane) - clampedScrollTop(pane);
  return below <= END_TOLERANCE_PX || !(rowPx > 0) ? 0 : Math.ceil(below / rowPx);
}

/** The line height of the pane in px; the page's own 20px row when the style says `normal`. */
export const paneRowPx = (pane: HTMLElement): number => parseFloat(getComputedStyle(pane).lineHeight) || 20;

/** Detect a pointer press landing on the container's vertical scrollbar track/thumb (LTR and RTL safe). */
export function isScrollbarPointer(pane: HTMLElement, clientX: number): boolean {
  const barWidth = pane.offsetWidth - pane.clientWidth;
  if (barWidth <= 0) return false;
  const rect = pane.getBoundingClientRect();
  const rtl = typeof getComputedStyle === "function" && getComputedStyle(pane).direction === "rtl";
  return rtl ? clientX < rect.left + barWidth : clientX > rect.left + pane.clientWidth;
}

export type ScrollObservation = {
  clamped: number;
  rawTop: number;
  movedUp: boolean;
  elastic: boolean;
};

export type ScrollInteraction = {
  readonly interacting: boolean;
  readonly elasticOrTouching: boolean;
  observeScroll(): ScrollObservation;
  syncClampedTop(): void;
  noteUpwardIntent(): void;
};

/**
 * Human-first scroll gesture tracker shared by ConversationPane and Quick Ask:
 * - Immediate upward detach on wheel (deltaY < 0, excluding ctrlKey pinch-zoom), touch drag down,
 *   scrollbar thumb drag, and upward navigation keys so streaming never fights the user.
 * - Elastic-safe scroll delta: bottom rubber-band rebound (maxScroll + 28 -> maxScroll) stays at
 *   clamped === maxScroll and never falsely triggers movedUp or drops follow-tail.
 */
export function createScrollInteraction(
  pane: HTMLElement,
  signal: AbortSignal,
  callbacks: {
    onCancelTail: () => void;
    onUserScrollUp: () => void;
    onInteractionEnd?: () => void;
  },
): ScrollInteraction {
  let touchActive = false;
  let thumbDragging = false;
  let lastTouchY: number | undefined;
  let upwardHoldUntil = 0;
  let prevClampedTop = clampedScrollTop(pane);

  const now = () => typeof performance !== "undefined" ? performance.now() : Date.now();

  function latchUpward(): void {
    upwardHoldUntil = now() + 140;
    callbacks.onCancelTail();
    callbacks.onUserScrollUp();
  }

  pane.addEventListener("wheel", (event) => {
    if (event.ctrlKey) return;
    if (event.deltaY < 0) latchUpward();
    else callbacks.onCancelTail();
  }, { signal, passive: true });

  pane.addEventListener("touchstart", (event) => {
    touchActive = true;
    lastTouchY = event.touches[0]?.clientY;
    callbacks.onCancelTail();
  }, { signal, passive: true });

  pane.addEventListener("touchmove", (event) => {
    touchActive = true;
    const y = event.touches[0]?.clientY;
    if (y !== undefined && lastTouchY !== undefined && y - lastTouchY > 2) {
      latchUpward();
    } else {
      callbacks.onCancelTail();
    }
    if (y !== undefined) lastTouchY = y;
  }, { signal, passive: true });

  const endTouch = (event: TouchEvent) => {
    if (event.touches.length > 0) {
      lastTouchY = event.touches[0]?.clientY;
      return;
    }
    if (!touchActive) return;
    touchActive = false;
    lastTouchY = undefined;
    callbacks.onInteractionEnd?.();
  };
  pane.addEventListener("touchend", endTouch, { signal, passive: true });
  pane.addEventListener("touchcancel", endTouch, { signal, passive: true });

  pane.addEventListener("pointerdown", (event) => {
    if (event.pointerType === "mouse" && isScrollbarPointer(pane, event.clientX)) {
      thumbDragging = true;
      latchUpward();
      const finishDrag = () => {
        if (!thumbDragging) return;
        thumbDragging = false;
        callbacks.onInteractionEnd?.();
      };
      window.addEventListener("pointerup", finishDrag, { signal, once: true, passive: true });
      window.addEventListener("pointercancel", finishDrag, { signal, once: true, passive: true });
    } else {
      callbacks.onCancelTail();
    }
  }, { signal, passive: true });

  pane.addEventListener("keydown", (event) => {
    if (event.ctrlKey && event.key === "End") return;
    if (event.key === "ArrowUp" || event.key === "PageUp" || event.key === "Home") {
      latchUpward();
    } else if (event.key === "ArrowDown" || event.key === "PageDown" || event.key === "End") {
      callbacks.onCancelTail();
    }
  }, { signal });

  return {
    get interacting() {
      return touchActive || thumbDragging || now() < upwardHoldUntil;
    },
    get elasticOrTouching() {
      return touchActive || thumbDragging || isElasticOverscrolling(pane);
    },
    observeScroll(): ScrollObservation {
      const clamped = clampedScrollTop(pane);
      const movedUp = clamped < prevClampedTop - 0.5;
      prevClampedTop = clamped;
      return { clamped, rawTop: pane.scrollTop, movedUp, elastic: isElasticOverscrolling(pane) };
    },
    syncClampedTop(): void {
      prevClampedTop = clampedScrollTop(pane);
    },
    noteUpwardIntent(): void {
      latchUpward();
    },
  };
}

/**
 * Native animate_to_tail critically damped spring solving against live document extent each frame.
 * Huge jumps (> 3 viewports) skip cleanly past off-screen filler so the visible arrival stays crisp
 * in 240-380ms and cancels instantly on any human gesture.
 */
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
      pane.scrollTop = maxScrollTop(pane);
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
      const initialEnd = maxScrollTop(pane);
      const maxGlide = pane.clientHeight * 3;
      let from = clampedScrollTop(pane);
      if (initialEnd - from > maxGlide) {
        from = initialEnd - maxGlide;
        pane.scrollTop = from;
      }
      const distance = Math.max(0, initialEnd - from);
      const duration = Math.min(380, Math.max(240, 220 + distance * 0.08));
      const started = performance.now();
      function advance(now: number) {
        if (!pane.clientHeight) { cancel(); return; }
        const elapsed = Math.max(0, now - started);
        if (elapsed >= duration) { finish(); return; }
        const end = maxScrollTop(pane);
        const t = (8.4 * elapsed) / duration;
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

/** First conversation item visible below the sticky session action bar (binary search O(log N)). */
export function visibleAnchor(pane: HTMLElement): HTMLElement | undefined {
  const items = pane.querySelectorAll<HTMLElement>("[data-conversation-item]");
  const nav = pane.querySelector<HTMLElement>(".transcript-nav");
  const top = pane.getBoundingClientRect().top + (nav ? nav.offsetHeight : 0);
  let begin = 0;
  let end = items.length;
  while (begin < end) {
    const middle = Math.floor((begin + end) / 2);
    if (items[middle]!.getBoundingClientRect().bottom > top) end = middle;
    else begin = middle + 1;
  }
  return items[begin];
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

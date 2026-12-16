import { afterEach, beforeEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  atTranscriptEnd,
  clampedScrollTop,
  createScrollInteraction,
  END_TOLERANCE_PX,
  isElasticOverscrolling,
  isScrollbarPointer,
  maxScrollTop,
  rowsBelow,
  tailScroll,
} from "../web/conversation-reading.ts";

class FakePane extends EventTarget {
  scrollHeight: number;
  clientHeight: number;
  scrollTop: number;
  offsetWidth: number;
  clientWidth: number;
  rectLeft = 0;

  constructor(scrollHeight = 2000, clientHeight = 500, scrollTop = 1500, offsetWidth = 800, clientWidth = 792) {
    super();
    this.scrollHeight = scrollHeight;
    this.clientHeight = clientHeight;
    this.scrollTop = scrollTop;
    this.offsetWidth = offsetWidth;
    this.clientWidth = clientWidth;
  }

  getBoundingClientRect() {
    return { left: this.rectLeft, top: 0, right: this.rectLeft + this.offsetWidth, bottom: this.clientHeight, width: this.offsetWidth, height: this.clientHeight };
  }
}

const globals = globalThis as unknown as Record<string, unknown>;
let savedWindow: unknown;
let savedDocument: unknown;
let savedMatchMedia: unknown;
let savedGetComputedStyle: unknown;
let savedRaf: unknown;
let savedCancelRaf: unknown;
let fakeWindow: EventTarget;

beforeEach(() => {
  savedWindow = globals.window;
  savedDocument = globals.document;
  savedMatchMedia = globals.matchMedia;
  savedGetComputedStyle = globals.getComputedStyle;
  savedRaf = globals.requestAnimationFrame;
  savedCancelRaf = globals.cancelAnimationFrame;
  fakeWindow = new EventTarget();
  globals.window = fakeWindow;
  globals.document = Object.assign(new EventTarget(), { hidden: false });
  globals.getComputedStyle = () => ({ direction: "ltr", lineHeight: "20px" });
  globals.matchMedia = () => Object.assign(new EventTarget(), { matches: false });
});

afterEach(() => {
  const restore = (key: string, value: unknown) => {
    if (value === undefined) delete globals[key];
    else globals[key] = value;
  };
  restore("window", savedWindow);
  restore("document", savedDocument);
  restore("matchMedia", savedMatchMedia);
  restore("getComputedStyle", savedGetComputedStyle);
  restore("requestAnimationFrame", savedRaf);
  restore("cancelAnimationFrame", savedCancelRaf);
});

test("elastic overscroll math clamps top (< 0) and bottom (> max) rubber-band positions safely", () => {
  const atBottomBounce = { scrollHeight: 1000, clientHeight: 400, scrollTop: 628 };
  expect(maxScrollTop(atBottomBounce)).toBe(600);
  expect(clampedScrollTop(atBottomBounce)).toBe(600);
  expect(isElasticOverscrolling(atBottomBounce)).toBe(true);
  expect(atTranscriptEnd(atBottomBounce)).toBe(true);
  expect(rowsBelow(atBottomBounce, 20)).toBe(0);

  const atTopBounce = { scrollHeight: 1000, clientHeight: 400, scrollTop: -32 };
  expect(clampedScrollTop(atTopBounce)).toBe(0);
  expect(isElasticOverscrolling(atTopBounce)).toBe(true);
  expect(atTranscriptEnd(atTopBounce)).toBe(false);
  expect(rowsBelow(atTopBounce, 20)).toBe(30);

  // Retina fractional DPR rounding within END_TOLERANCE_PX still counts as at-end.
  expect(atTranscriptEnd({ scrollHeight: 1000, clientHeight: 400, scrollTop: 600 - END_TOLERANCE_PX })).toBe(true);
  expect(atTranscriptEnd({ scrollHeight: 1000, clientHeight: 400, scrollTop: 600 - END_TOLERANCE_PX - 0.5 })).toBe(false);
});

test("bottom elastic rebound (max + 28 -> max) never reports movedUp or detaches follow-tail", () => {
  const pane = new FakePane(1000, 400, 600);
  const controller = new AbortController();
  const interaction = createScrollInteraction(pane as unknown as HTMLElement, controller.signal, {
    onCancelTail: () => {},
    onUserScrollUp: () => {},
  });

  pane.scrollTop = 628;
  expect(interaction.observeScroll()).toEqual({ clamped: 600, rawTop: 628, movedUp: false, elastic: true });

  pane.scrollTop = 612;
  expect(interaction.observeScroll()).toEqual({ clamped: 600, rawTop: 612, movedUp: false, elastic: true });

  pane.scrollTop = 600;
  expect(interaction.observeScroll()).toEqual({ clamped: 600, rawTop: 600, movedUp: false, elastic: false });

  // Genuine upward movement below maxScroll reports movedUp immediately.
  pane.scrollTop = 580;
  expect(interaction.observeScroll()).toEqual({ clamped: 580, rawTop: 580, movedUp: true, elastic: false });
  controller.abort();
});

test("createScrollInteraction detaches immediately on upward wheel, touch drag down, scrollbar drag, and upward keys, while ignoring ctrlKey pinch-zoom", () => {
  const pane = new FakePane(2000, 500, 1500, 800, 792);
  const controller = new AbortController();
  let cancels = 0;
  let detachUps = 0;
  let ends = 0;

  const interaction = createScrollInteraction(pane as unknown as HTMLElement, controller.signal, {
    onCancelTail: () => { cancels++; },
    onUserScrollUp: () => { detachUps++; },
    onInteractionEnd: () => { ends++; },
  });

  // Pinch-zoom wheel (ctrlKey: true) must NOT detach or cancel tail.
  pane.dispatchEvent(Object.assign(new Event("wheel"), { deltaY: -20, ctrlKey: true }));
  expect(cancels).toBe(0);
  expect(detachUps).toBe(0);

  // Upward wheel detaches immediately and engages grace window.
  pane.dispatchEvent(Object.assign(new Event("wheel"), { deltaY: -12, ctrlKey: false }));
  expect(cancels).toBe(1);
  expect(detachUps).toBe(1);
  expect(interaction.interacting).toBe(true);

  // Touch drag downward (finger moves +15px Y => scrolling document UP) detaches immediately.
  pane.dispatchEvent(Object.assign(new Event("touchstart"), { touches: [{ clientY: 300 }] }));
  expect(interaction.elasticOrTouching).toBe(true);
  pane.dispatchEvent(Object.assign(new Event("touchmove"), { touches: [{ clientY: 315 }] }));
  expect(detachUps).toBe(2);
  pane.dispatchEvent(Object.assign(new Event("touchend"), { touches: [] }));
  expect(ends).toBe(1);

  // Mouse press in scrollbar gutter sets thumb dragging until pointerup.
  expect(isScrollbarPointer(pane as unknown as HTMLElement, 796)).toBe(true);
  expect(isScrollbarPointer(pane as unknown as HTMLElement, 400)).toBe(false);
  pane.dispatchEvent(Object.assign(new Event("pointerdown"), { pointerType: "mouse", clientX: 796 }));
  expect(detachUps).toBe(3);
  expect(interaction.elasticOrTouching).toBe(true);
  fakeWindow.dispatchEvent(new Event("pointerup"));
  expect(ends).toBe(2);

  // Upward keyboard navigation detaches; Ctrl+End does not.
  pane.dispatchEvent(Object.assign(new Event("keydown"), { key: "End", ctrlKey: true }));
  expect(detachUps).toBe(3);
  pane.dispatchEvent(Object.assign(new Event("keydown"), { key: "PageUp", ctrlKey: false }));
  expect(detachUps).toBe(4);
  controller.abort();
});

test("tailScroll skips huge off-screen distances before gliding smoothly and settles on reduced-motion", () => {
  const frames: ((now: number) => void)[] = [];
  globals.requestAnimationFrame = (cb: (now: number) => void) => {
    frames.push(cb);
    return frames.length;
  };
  globals.cancelAnimationFrame = () => {};

  const pane = new FakePane(8000, 500, 0);
  const controller = new AbortController();
  let settled = 0;
  const tail = tailScroll(pane as unknown as HTMLElement, controller.signal, () => { settled++; });

  tail.start();
  expect(tail.running).toBe(true);
  // 7500px > 3 * 500px (1500px), so huge off-screen filler is skipped cleanly to 6000 before gliding.
  expect(pane.scrollTop).toBe(6000);
  expect(frames.length).toBe(1);

  // Finish after duration settles cleanly at maxScrollTop.
  frames.at(-1)!(performance.now() + 600);
  expect(tail.running).toBe(false);
  expect(settled).toBe(1);
  expect(pane.scrollTop).toBe(7500);

  // Reduced motion settles immediately without scheduling frames.
  globals.matchMedia = () => Object.assign(new EventTarget(), { matches: true });
  pane.scrollTop = 200;
  const reducedTail = tailScroll(pane as unknown as HTMLElement, controller.signal, () => { settled++; });
  reducedTail.start();
  expect(reducedTail.running).toBe(false);
  expect(pane.scrollTop).toBe(7500);
  expect(settled).toBe(2);
  controller.abort();
});

test("CSS enforces outer chrome overscroll lock, horizontal code/table guard, and non-trapping inline boxes", () => {
  const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
  expect(read("app.css")).toMatch(/html,\s*body\s*\{[^}]*overscroll-behavior:\s*none;/);
  expect(read("AnswerText.svelte")).toContain("overscroll-behavior-x: contain;");
  expect(read("ToolOutput.svelte")).toContain("overscroll-behavior-x: contain;");
  expect(read("ToolOutput.svelte")).toContain("overscroll-behavior-y: auto;");
  expect(read("WorkDiff.svelte")).toContain("overscroll-behavior-x: contain; overscroll-behavior-y: auto;");
  expect(read("ConversationPane.svelte")).toContain("contain: style;");
  expect(read("ConversationPane.svelte")).not.toContain("contain: layout");
});

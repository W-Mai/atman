import { chars } from "./tool-card.ts";

const graphemes = (text: string): string[] => [...new Intl.Segmenter(undefined, { granularity: "grapheme" }).segment(text)].map(part => part.segment);

/** The longest start of `parts` that fits in `max` cells; never splits a grapheme (width.rs `grapheme_prefix`). */
function prefix(parts: readonly string[], max: number): string {
  let out = "", used = 0;
  for (const part of parts) {
    const width = chars(part);
    if (used + width > max) break;
    out += part; used += width;
  }
  return out;
}

/** The longest end of `parts` that fits in `max` cells (width.rs `grapheme_suffix`). */
function suffix(parts: readonly string[], max: number): string {
  let out = "", used = 0;
  for (let at = parts.length - 1; at >= 0; at--) {
    const width = chars(parts[at]!);
    if (used + width > max) break;
    out = parts[at] + out; used += width;
  }
  return out;
}

/**
 * Cut `text` to `max` cells with an ellipsis in the middle: half of the room for the start, the rest for the end.
 * A copy of the terminal's `middle_truncate` (width.rs:82-96), which the project rows use (project_sidebar.rs:1710).
 */
export function middleTruncate(text: string, max: number): string {
  if (chars(text) <= max) return text;
  if (max <= 1) return "…";
  const parts = graphemes(text);
  const head = prefix(parts, Math.floor((max - 1) / 2));
  return `${head}…${suffix(parts, Math.max(0, max - chars(head) - 1))}`;
}

let observer: ResizeObserver | undefined;
const full = new WeakMap<Element, string>();

/** The width of one cell of `element`'s font, in px, measured on a hidden run of digits. */
function cellWidth(element: HTMLElement): number {
  const probe = element.ownerDocument.createElement("span");
  probe.style.cssText = "position:absolute;visibility:hidden;white-space:pre";
  probe.textContent = "0".repeat(32);
  element.append(probe);
  const width = probe.getBoundingClientRect().width / 32;
  probe.remove();
  return width;
}

function fit(element: HTMLElement): void {
  const text = full.get(element);
  const cell = cellWidth(element);
  if (text === undefined || !(cell > 0)) return;
  // The box is as wide as its grid column whatever it holds, so rewriting the text cannot change the size observed.
  element.textContent = middleTruncate(text, Math.floor(element.clientWidth / cell));
}

/** Show `text` in `element` cut in the middle to the cells that fit, and again whenever the box is resized. */
export function showCutPath(element: HTMLElement, text: string): void {
  element.title = text;
  element.textContent = text;
  full.set(element, text);
  observer ??= new ResizeObserver(entries => { for (const { target } of entries) if (target instanceof HTMLElement) fit(target); });
  observer.observe(element);
}

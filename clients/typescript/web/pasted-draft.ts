// Only the textarea sees markers. Draft storage, recovery and submission always receive text.
type Fold = { at: number; marker: string; text: string };
export class PastedDraft {
  shown = "";
  text = "";
  #folds: Fold[] = [];
  #serial = 0;

  get lastFold(): number | undefined { return this.#folds.at(-1)?.at; }

  sync(text: string): void {
    if (this.text === text) return;
    this.shown = this.text = text;
    this.#folds = [];
    this.#serial = 0;
  }

  #content(start: number, end: number): string {
    let result = "";
    let at = start;
    for (const fold of this.#folds) {
      if (fold.at >= end) break;
      if (fold.at < start || fold.at + fold.marker.length > end) continue;
      result += this.shown.slice(at, fold.at) + fold.text;
      at = fold.at + fold.marker.length;
    }
    return result + this.shown.slice(at, end);
  }

  copy(start: number, end: number): string | undefined {
    if (!this.#folds.some(f => start <= f.at && f.at + f.marker.length <= end)) return;
    return this.#content(start, end);
  }

  #splice(start: number, end: number, value: string, pasted?: Fold): number {
    const shift = value.length - (end - start);
    const before = this.#folds.filter(f => f.at + f.marker.length <= start);
    const after = this.#folds.filter(f => f.at >= end).map(f => ({...f, at: f.at + shift}));
    this.#folds = pasted ? [...before, pasted, ...after] : [...before, ...after];
    this.shown = this.shown.slice(0, start) + value + this.shown.slice(end);
    this.text = this.#content(0, this.shown.length);
    return start + value.length;
  }

  expand(at: number): number | undefined {
    const fold = this.#folds.find(f => f.at <= at && at <= f.at + f.marker.length);
    if (fold) return this.#splice(fold.at, fold.at + fold.marker.length, fold.text);
  }

  replace(start: number, end: number, value: string, paste = false): number {
    // Typing inside a marker reveals its source. Replacing an entire selected marker removes it.
    for (const fold of [...this.#folds].reverse()) {
      const last = fold.at + fold.marker.length;
      if (!(fold.at < start && start < last) && !(fold.at < end && end < last)) continue;
      const map = (offset: number) => offset <= fold.at ? offset : offset < last
        ? fold.at + fold.text.length : offset + fold.text.length - fold.marker.length;
      this.#splice(fold.at, last, fold.text);
      start = map(start);
      end = map(end);
    }
    if (paste) {
      let lines = 1, chars = 0;
      for (const point of value) {
        chars++;
        if (point === "\n") lines++;
      }
      if (lines > 5 || chars > 500) {
        const serial = ++this.#serial;
        const marker = `[Pasted Text: ${lines} lines, ${chars} chars${serial === 1 ? "" : " #" + serial}]`;
        return this.#splice(start, end, marker, { at: start, marker, text: value });
      }
    }
    return this.#splice(start, end, value);
  }

  input(next: string, selection?: readonly [number, number]): number | undefined {
    if (!this.#folds.length) {
      this.shown = this.text = next;
      return;
    }
    const old = this.shown;
    let start = 0;
    const prefix = Math.min(old.length, next.length, selection?.[0] ?? Infinity);
    while (start < prefix && old[start] === next[start]) start++;
    let suffix = 0;
    const tail = Math.min(old.length - (selection?.[1] ?? start), next.length - start);
    while (suffix < tail && old[old.length - suffix - 1] === next[next.length - suffix - 1]) suffix++;
    const caret = this.replace(start, old.length - suffix, next.slice(start, next.length - suffix));
    if (next !== this.shown) return caret;
  }
}

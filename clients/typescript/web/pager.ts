export type PageRange = {
  /** The footer is shown only when there is more than one page or the first page was left. */
  visible: boolean;
  /** Offset of the previous page, or undefined on the first page. */
  prev: number | undefined;
  /** Offset of the next page, or undefined on the last page. */
  next: number | undefined;
  text: string;
};

/** Which footer buttons are off. Offset 0 is a real previous page, so test for `undefined`, not for falsy. */
export function pagerDisabled(range: Pick<PageRange, "prev" | "next">, busy: boolean): { prev: boolean; next: boolean } {
  return { prev: busy || range.prev === undefined, next: busy || range.next === undefined };
}

export function pageRange(offset: number, count: number, total: number, size: number): PageRange {
  const from = Math.min(total, offset + 1);
  return {
    visible: total > size || offset > 0,
    prev: offset > 0 ? Math.max(0, offset - size) : undefined,
    next: offset + size < total ? offset + size : undefined,
    text: `${from}–${offset + count} / ${total}`,
  };
}

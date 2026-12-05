export type PageRange = {
  /** The footer is shown only when there is more than one page or the first page was left. */
  visible: boolean;
  /** Offset of the previous page, or undefined on the first page. */
  prev: number | undefined;
  /** Offset of the next page, or undefined on the last page. */
  next: number | undefined;
  text: string;
};

export function pageRange(offset: number, count: number, total: number, size: number): PageRange {
  const from = Math.min(total, offset + 1);
  return {
    visible: total > size || offset > 0,
    prev: offset > 0 ? Math.max(0, offset - size) : undefined,
    next: offset + size < total ? offset + size : undefined,
    text: `${from}–${offset + count} / ${total}`,
  };
}

// The browser supplies grapheme boundaries, bidi ordering and wrapped line geometry.
type Point = { node: Node; offset: number };

export class ReaderSelection {
  private focus: Point;
  private anchor: Point | undefined;
  private readonly resize: ResizeObserver;
  readonly text: string;

  private constructor(private surface: HTMLElement, private first: Text, private last: Text, selection: Selection) {
    this.text = surface.textContent ?? "";
    this.focus = selection.focusNode && surface.contains(selection.focusNode)
      ? {node: selection.focusNode, offset: selection.focusOffset} : {node: first, offset: 0};
    this.resize = new ResizeObserver(() => this.drawCaret(false));
    this.resize.observe(surface);
    this.surface.classList.add("selecting");
  }

  static start(surface: HTMLElement) {
    const texts = document.createTreeWalker(surface, NodeFilter.SHOW_TEXT, {
      acceptNode: node => node.textContent ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP,
    });
    const first = texts.firstChild();
    texts.currentNode = surface;
    const last = texts.lastChild();
    const selection = window.getSelection();
    if (first instanceof Text && last instanceof Text && selection && typeof selection.modify === "function")
      return new ReaderSelection(surface, first, last, selection);
  }

  move(key: string) {
    const selection = window.getSelection();
    if (!selection || !this.surface.contains(this.focus.node) || !this.surface.contains(this.first) ||
      !this.surface.contains(this.last) || (this.first === this.last && this.first.data !== this.text)) return;
    if (key === "v" || key === "V") this.anchor = this.focus;
    else if (key === "g" || key === "Home") this.focus = {node: this.first, offset: 0};
    else if (key === "G" || key === "End") this.focus = {node: this.last, offset: this.last.length};
    else {
      const up = key === "k" || key === "ArrowUp";
      const down = key === "j" || key === "ArrowDown";
      const left = key === "h" || key === "ArrowLeft";
      selection.collapse(this.focus.node, this.focus.offset);
      selection.modify("move", up ? "backward" : down ? "forward" : left ? "left" : "right", up || down ? "line" : "character");
      if (selection.focusNode && this.surface.contains(selection.focusNode)) {
        this.focus = {node: selection.focusNode, offset: selection.focusOffset};
      } else {
        this.focus = up || left ? {node: this.first, offset: 0} : {node: this.last, offset: this.last.length};
      }
    }
    const anchor = this.anchor ?? this.focus;
    selection.setBaseAndExtent(anchor.node, anchor.offset, this.focus.node, this.focus.offset);
    this.drawCaret(true);
  }

  private drawCaret(scroll: boolean) {
    if (!this.surface.isConnected || !this.surface.contains(this.focus.node) ||
      (this.first === this.last && this.first.data !== this.text)) return;
    const range = document.createRange();
    range.setStart(this.focus.node, this.focus.offset);
    range.collapse(true);
    const rect = range.getBoundingClientRect();
    if (!rect.height) return;
    const box = this.surface.getBoundingClientRect();
    this.surface.style.setProperty("--cursor-x", (rect.left - box.left + this.surface.scrollLeft) + "px");
    this.surface.style.setProperty("--cursor-y", (rect.top - box.top + this.surface.scrollTop) + "px");
    this.surface.style.setProperty("--cursor-height", rect.height + "px");
    if (scroll) {
      this.surface.scrollTop += Math.min(0, rect.top - box.top) + Math.max(0, rect.bottom - box.bottom);
      this.surface.scrollLeft += Math.min(0, rect.left - box.left) + Math.max(0, rect.right - box.right);
    }
  }

  close() {
    this.resize.disconnect();
    this.surface.classList.remove("selecting");
    const selection = window.getSelection();
    if (selection && this.surface.contains(selection.anchorNode) && this.surface.contains(selection.focusNode)) selection.removeAllRanges();
  }
}

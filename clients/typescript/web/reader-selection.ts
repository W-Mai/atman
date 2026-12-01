// The browser supplies grapheme boundaries, bidi ordering and wrapped line geometry.
export class ReaderSelection {
  private focus: number;
  private anchor: number | undefined;
  private readonly resize: ResizeObserver;
  readonly text: string;

  constructor(private surface: HTMLElement, private node: Text, selection: Selection) {
    this.text = node.data;
    this.focus = selection.focusNode === node ? selection.focusOffset : 0;
    this.resize = new ResizeObserver(() => this.drawCaret(false));
    this.resize.observe(surface);
    this.surface.classList.add("selecting");
  }

  static start(surface: HTMLElement) {
    const node = surface.firstChild;
    const selection = window.getSelection();
    if (node instanceof Text && node.length && selection && typeof selection.modify === "function")
      return new ReaderSelection(surface, node, selection);
  }

  move(key: string) {
    const selection = window.getSelection();
    if (!selection || this.node.data !== this.text || this.node.parentNode !== this.surface) return;
    if (key === "v" || key === "V") this.anchor = this.focus;
    else if (key === "g" || key === "Home") this.focus = 0;
    else if (key === "G" || key === "End") this.focus = this.node.length;
    else {
      const up = key === "k" || key === "ArrowUp";
      const down = key === "j" || key === "ArrowDown";
      const left = key === "h" || key === "ArrowLeft";
      selection.collapse(this.node, this.focus);
      selection.modify("move", up ? "backward" : down ? "forward" : left ? "left" : "right", up || down ? "line" : "character");
      if (selection.focusNode === this.node) this.focus = selection.focusOffset;
      else this.focus = up || left ? 0 : this.node.length;
    }
    selection.setBaseAndExtent(this.node, this.anchor ?? this.focus, this.node, this.focus);
    this.drawCaret(true);
  }

  private drawCaret(scroll: boolean) {
    if (!this.node.isConnected || this.node.data !== this.text) return;
    const range = document.createRange();
    range.setStart(this.node, this.focus);
    range.collapse(true);
    const rect = range.getBoundingClientRect();
    if (!rect.height) return;
    const box = this.surface.getBoundingClientRect();
    this.surface.style.setProperty("--cursor-x", (rect.left - box.left + this.surface.scrollLeft) + "px");
    this.surface.style.setProperty("--cursor-y", (rect.top - box.top + this.surface.scrollTop) + "px");
    this.surface.style.setProperty("--cursor-height", rect.height + "px");
    if (scroll) this.surface.scrollTop += Math.min(0, rect.top - box.top) + Math.max(0, rect.bottom - box.bottom);
  }

  close() {
    this.resize.disconnect();
    this.surface.classList.remove("selecting");
    const selection = window.getSelection();
    if (selection?.anchorNode === this.node && selection.focusNode === this.node) selection.removeAllRanges();
  }
}

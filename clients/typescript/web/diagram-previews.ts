import {
  downloadDiagramSvg,
  inlineStageHeight,
  mountMermaidStage,
  type DiagramStageHandle,
  type DiagramZoomAction,
} from "./diagram-renderer.ts";

type MountedDiagram = {
  figure: HTMLElement;
  source: string;
  dark: boolean;
  handle: DiagramStageHandle;
  visible: boolean;
  lastUsed: number;
};

const MAX_LIVE_STAGES = 10;

export class DiagramPreviews {
  #mounted = new Map<HTMLElement, MountedDiagram>();
  #tick = 0;

  #evictIfNeeded() {
    if (this.#mounted.size <= MAX_LIVE_STAGES) return;
    const candidates = [...this.#mounted.values()]
      .filter((entry) => !entry.visible)
      .sort((a, b) => a.lastUsed - b.lastUsed);
    for (const candidate of candidates) {
      if (this.#mounted.size <= MAX_LIVE_STAGES) break;
      candidate.handle.destroy();
      candidate.figure.classList.remove("diagram-ready");
      candidate.figure.querySelector<HTMLElement>(".diagram-preview")?.replaceChildren();
      this.#mounted.delete(candidate.figure);
    }
  }

  #mount(figure: HTMLElement, source: string, dark: boolean) {
    const existing = this.#mounted.get(figure);
    if (existing) {
      existing.visible = true;
      existing.lastUsed = ++this.#tick;
      if (existing.source !== source || existing.dark !== dark) {
        existing.source = source;
        existing.dark = dark;
        existing.handle.update(source, dark);
      }
      return;
    }

    const preview = figure.querySelector<HTMLElement>(".diagram-preview");
    const errorBox = figure.querySelector<HTMLElement>(".diagram-error");
    const scaleBadge = figure.querySelector<HTMLElement>("[data-diagram-scale]");
    if (!preview) return;

    preview.style.height = "220px";
    const handle = mountMermaidStage(preview, {
      source,
      dark,
      mode: "inline",
      onState(state) {
        if (!figure.isConnected) return;
        if (state.status === "ready") {
          figure.classList.add("diagram-ready");
          figure.classList.remove("diagram-failed");
          preview.style.height = `${inlineStageHeight(state.height)}px`;
          if (scaleBadge) scaleBadge.textContent = `${Math.round(state.scale * 100)}%`;
          if (errorBox) { errorBox.hidden = true; errorBox.textContent = ""; }
        } else if (state.status === "error") {
          figure.classList.remove("diagram-ready");
          figure.classList.add("diagram-failed");
          preview.style.height = "";
          if (errorBox) {
            errorBox.hidden = false;
            errorBox.textContent = `Mermaid syntax error: ${state.message}`;
          }
        }
      },
    });

    this.#mounted.set(figure, {
      figure,
      source,
      dark,
      handle,
      visible: true,
      lastUsed: ++this.#tick,
    });
    this.#evictIfNeeded();
  }

  zoom(figure: HTMLElement, action: DiagramZoomAction) {
    this.#mounted.get(figure)?.handle.zoom(action);
  }

  async exportSvg(figure: HTMLElement) {
    const entry = this.#mounted.get(figure);
    if (!entry) return;
    try {
      const svg = await entry.handle.exportSvg();
      if (svg) downloadDiagramSvg(svg);
    } catch { /* Export optional. */ }
  }

  retain(figures: Set<HTMLElement>) {
    for (const [figure, entry] of this.#mounted) {
      if (!figures.has(figure) || !figure.isConnected) {
        entry.handle.destroy();
        this.#mounted.delete(figure);
      }
    }
  }

  destroyAll() {
    for (const entry of this.#mounted.values()) entry.handle.destroy();
    this.#mounted.clear();
  }

  observe(root: HTMLElement, dark: boolean, skipLast = false) {
    const allFigures = [...root.querySelectorAll<HTMLElement>(".answer-diagram")];
    const figures = skipLast && allFigures.length > 0 ? allFigures.slice(0, -1) : allFigures;
    const activeSet = new Set(figures);
    this.retain(activeSet);

    const observer = new IntersectionObserver(
      (entries) => {
        for (const { target, isIntersecting } of entries) {
          const figure = target as HTMLElement;
          const existing = this.#mounted.get(figure);
          if (existing) existing.visible = isIntersecting;
          if (!isIntersecting) continue;
          const source = figure.querySelector("pre code")?.textContent ?? "";
          if (!source.trim()) continue;
          this.#mount(figure, source, dark);
        }
      },
      { rootMargin: "240px 0px" },
    );

    for (const figure of figures) {
      const existing = this.#mounted.get(figure);
      const source = figure.querySelector("pre code")?.textContent ?? "";
      if (existing && (existing.source !== source || existing.dark !== dark)) {
        existing.source = source;
        existing.dark = dark;
        existing.handle.update(source, dark);
      }
      observer.observe(figure);
    }

    return () => {
      observer.disconnect();
    };
  }
}

import { renderDiagram } from "./diagram-renderer.ts";

export type DiagramImage = { url?: string; error?: string };

type CachedImage = { controller: AbortController; value: Promise<DiagramImage>; url?: string };

export class DiagramPreviews {
  #images = new Map<string, CachedImage>();

  read(source: string, dark: boolean): Promise<DiagramImage> {
    const key = JSON.stringify([dark, source]);
    const cached = this.#images.get(key);
    if (cached) return cached.value;
    const controller = new AbortController();
    const entry: CachedImage = { controller, value:
      renderDiagram(source, dark, controller.signal).then(blob => {
        controller.signal.throwIfAborted();
        entry.url = URL.createObjectURL(blob);
        return {url: entry.url};
      }).catch(() => ({error: "Diagram unavailable. Showing source."})),
    };
    this.#images.set(key, entry);
    return entry.value;
  }

  retain(sources: Set<string>, dark: boolean) {
    const keys = new Set([...sources].map(source => JSON.stringify([dark, source])));
    for (const [key, entry] of this.#images) if (!keys.has(key)) {
      entry.controller.abort();
      if (entry.url) URL.revokeObjectURL(entry.url);
      this.#images.delete(key);
    }
  }

  observe(root: HTMLElement, dark: boolean) {
    const sources = new Set<string>();
    const observer = new IntersectionObserver(entries => {
      for (const {target, isIntersecting} of entries) {
        if (!isIntersecting) continue;
        observer.unobserve(target);
        const code = target.querySelector("pre code");
        const preview = target.querySelector<HTMLElement>(".diagram-preview");
        if (!code || !preview) continue;
        const source = code.textContent ?? "";
        void this.read(source, dark).then(({url, error}) => {
          if (!visible || !root.contains(target)) return;
          if (url) {
            const img = new Image();
            img.alt = "Mermaid diagram";
            img.src = url;
            preview.replaceChildren(img);
            target.classList.add("diagram-ready");
          } else preview.textContent = error ?? "";
        });
      }
    });
    let visible = true;
    for (const figure of root.querySelectorAll(".answer-diagram")) {
      sources.add(figure.querySelector("pre code")?.textContent ?? "");
      figure.classList.remove("diagram-ready");
      figure.querySelector(".diagram-preview")?.replaceChildren();
      observer.observe(figure);
    }
    this.retain(sources, dark);
    return () => { visible = false; observer.disconnect(); };
  }
}

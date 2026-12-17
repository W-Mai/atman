// Interactive sandboxed Mermaid stage mounted inside <iframe sandbox="allow-scripts">.
// Untrusted SVG never enters the workbench DOM.

export type DiagramMode = "inline" | "fullscreen";
export type DiagramZoomAction = "in" | "out" | "fit" | "reset";

export type DiagramPalette = {
  bg: string;
  surface: string;
  panel: string;
  band: string;
  codeBg: string;
  fg: string;
  muted: string;
  heading: string;
  accent: string;
  line: string;
  warn: string;
  danger: string;
  success: string;
  font: string;
};

export type DiagramStageState =
  | { status: "loading" }
  | { status: "ready"; width: number; height: number; scale: number }
  | { status: "error"; message: string };

export type DiagramStageHandle = {
  update(source: string, dark: boolean): void;
  zoom(action: DiagramZoomAction): void;
  exportSvg(): Promise<string>;
  destroy(): void;
};

const MAX_MERMAID_CHARS = 65536;

export function readDiagramPalette(dark: boolean): DiagramPalette {
  const style = typeof document !== "undefined" && typeof getComputedStyle === "function"
    ? getComputedStyle(document.documentElement)
    : undefined;
  const read = (name: string, fallback: string) => style?.getPropertyValue(name).trim() || fallback;
  return {
    bg: read("--bg", dark ? "#141619" : "#f7f7f6"),
    surface: read("--surface", dark ? "#1c1f24" : "#ffffff"),
    panel: read("--panel", dark ? "#22262d" : "#f1f1ef"),
    band: read("--band", dark ? "#191c20" : "#ecece9"),
    codeBg: read("--code-bg", dark ? "#171a1f" : "#f3f3f1"),
    fg: read("--fg", dark ? "#e3e6eb" : "#1f2328"),
    muted: read("--muted", dark ? "#9098a3" : "#5c6470"),
    heading: read("--heading", dark ? "#f3f5f8" : "#111317"),
    accent: read("--accent", dark ? "#5ad1c5" : "#0b7c74"),
    line: read("--line", dark ? "#313741" : "#d5d8de"),
    warn: read("--warn", dark ? "#e5b567" : "#9a6700"),
    danger: read("--danger", dark ? "#e06c75" : "#cf222e"),
    success: read("--success", dark ? "#7bc96f" : "#1a7f37"),
    font: read("--atman-mono", "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace"),
  };
}

export function downloadDiagramSvg(svg: string, filename = "diagram.svg"): void {
  if (!svg) return;
  const blob = new Blob([svg], { type: "image/svg+xml;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
}

export function inlineStageHeight(naturalHeight: number): number {
  const maxPx = typeof window !== "undefined" ? Math.min(520, Math.round(window.innerHeight * 0.58)) : 520;
  return Math.round(Math.min(maxPx, Math.max(180, naturalHeight + 36)));
}

export function mountMermaidStage(
  container: HTMLElement,
  options: {
    source: string;
    dark: boolean;
    mode: DiagramMode;
    onState: (state: DiagramStageState) => void;
    onNodeClick?: (node: { nodeId: string; label: string }) => void;
  },
): DiagramStageHandle {
  let destroyed = false;
  let ready = false;
  let currentSource = options.source;
  let currentDark = options.dark;
  let lastDims = { width: 0, height: 0 };
  let exportPending: { resolve: (svg: string) => void; reject: (err: Error) => void; timer: ReturnType<typeof setTimeout> } | undefined;

  const iframe = document.createElement("iframe");
  iframe.className = "diagram-stage";
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.title = "Mermaid diagram";
  iframe.setAttribute("loading", "eager");

  const { port1, port2 } = new MessageChannel();

  const rejectExport = (reason: string) => {
    if (!exportPending) return;
    clearTimeout(exportPending.timer);
    exportPending.reject(new Error(reason));
    exportPending = undefined;
  };

  let readyTimer: ReturnType<typeof setTimeout> | undefined = setTimeout(() => {
    if (!destroyed && !ready) {
      options.onState({ status: "error", message: "Diagram renderer timed out." });
    }
  }, 12_000);

  const sendRender = () => {
    if (destroyed || !ready) return;
    if (currentSource.length > MAX_MERMAID_CHARS) {
      options.onState({ status: "error", message: "Diagram exceeds 64 KiB limit." });
      return;
    }
    options.onState({ status: "loading" });
    port1.postMessage({
      type: "render",
      source: currentSource,
      dark: currentDark,
      palette: readDiagramPalette(currentDark),
      mode: options.mode,
    });
  };

  port1.onmessage = ({ data }) => {
    if (destroyed || !data || typeof data !== "object") return;
    if (data.type === "ready") {
      ready = true;
      if (readyTimer) { clearTimeout(readyTimer); readyTimer = undefined; }
      sendRender();
      return;
    }
    if (data.type === "rendered") {
      const width = typeof data.width === "number" ? data.width : 0;
      const height = typeof data.height === "number" ? data.height : 0;
      const scale = typeof data.scale === "number" ? data.scale : 1;
      lastDims = { width, height };
      options.onState({ status: "ready", width, height, scale });
      return;
    }
    if (data.type === "scale") {
      if (typeof data.scale === "number" && lastDims.width > 0) {
        options.onState({ status: "ready", width: lastDims.width, height: lastDims.height, scale: data.scale });
      }
      return;
    }
    if (data.type === "svg") {
      if (exportPending) {
        clearTimeout(exportPending.timer);
        const { resolve } = exportPending;
        exportPending = undefined;
        resolve(typeof data.svg === "string" ? data.svg : "");
      }
      return;
    }
    if (data.type === "node_click") {
      const nodeId = typeof data.nodeId === "string" ? data.nodeId.trim() : "";
      const label = typeof data.label === "string" ? data.label.trim() : "";
      if (nodeId || label) {
        options.onNodeClick?.({ nodeId: nodeId || label, label: label || nodeId });
      }
      return;
    }
    if (data.type === "error") {
      const message = typeof data.message === "string" && data.message.trim()
        ? data.message
        : "Mermaid diagram could not be rendered.";
      options.onState({ status: "error", message });
    }
  };

  iframe.addEventListener("load", () => {
    if (!destroyed) {
      iframe.contentWindow?.postMessage("atman-diagram", "*", [port2]);
    }
  }, { once: true });

  options.onState({ status: "loading" });
  iframe.src = new URL("./assets/diagram.html", location.href).href;
  container.replaceChildren(iframe);

  return {
    update(source: string, dark: boolean) {
      if (destroyed) return;
      if (source === currentSource && dark === currentDark) return;
      currentSource = source;
      currentDark = dark;
      sendRender();
    },
    zoom(action: DiagramZoomAction) {
      if (!destroyed && ready) {
        port1.postMessage({ type: "zoom", action });
      }
    },
    exportSvg(): Promise<string> {
      if (destroyed || !ready) return Promise.reject(new Error("Diagram is not ready"));
      rejectExport("Superseded SVG export");
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => rejectExport("SVG export timed out"), 5000);
        exportPending = { resolve, reject, timer };
        port1.postMessage({ type: "export_svg" });
      });
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      if (readyTimer) { clearTimeout(readyTimer); readyTimer = undefined; }
      rejectExport("Diagram viewer closed");
      port1.close();
      iframe.remove();
    },
  };
}

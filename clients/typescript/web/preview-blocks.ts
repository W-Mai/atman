import type { Dtos } from "../src/index.ts";
import type { DiagramPalette } from "./diagram-renderer.ts";

export type PreviewBlockRef = Readonly<{
  projectId: string;
  topicId: string;
  blockId: string;
  title?: string;
  kind?: string;
  url?: string;
}>;

export type ReadPreviewBlock = (
  projectId: string,
  topicId: string,
  blockId: string,
  signal: AbortSignal,
) => Promise<Dtos["FlowPreviewBlockResponse"]>;

const VALID_ID = /^[A-Za-z0-9_-]{1,128}$/;
const ALLOWED_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

/** Parse a `preview.push` tool result into a verified preview block reference. */
export function previewBlockRef(
  tool: string | undefined,
  preview: string | null | undefined,
): PreviewBlockRef | undefined {
  if (!preview) return undefined;
  if (tool && tool !== "preview.push") return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(preview);
  } catch {
    return undefined;
  }
  if (!parsed || typeof parsed !== "object") return undefined;
  const obj = parsed as Record<string, unknown>;
  if (obj.status !== "ok") return undefined;
  const projectId = typeof obj.project_id === "string" ? obj.project_id : "";
  const topicId = typeof obj.topic_id === "string" ? obj.topic_id : "";
  const blockId = typeof obj.block_id === "string" ? obj.block_id : "";
  if (!VALID_ID.test(projectId) || !VALID_ID.test(topicId) || !VALID_ID.test(blockId)) {
    return undefined;
  }
  const title = typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : undefined;
  const kind = typeof obj.kind === "string" && obj.kind.trim() ? obj.kind.trim() : undefined;
  const url = typeof obj.url === "string" && obj.url.trim() ? obj.url.trim() : undefined;
  return {
    projectId,
    topicId,
    blockId,
    ...(title ? { title } : {}),
    ...(kind ? { kind } : {}),
    ...(url ? { url } : {}),
  };
}

/**
 * Wrap an untrusted HTML preview fragment with a locked-down CSP and Atman theme base styles
 * for rendering inside `<iframe sandbox="allow-scripts" srcdoc={...}>` (strictly opaque origin).
 */
export function wrapSandboxedHtml(fragment: string, dark: boolean, palette: DiagramPalette): string {
  const csp =
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; " +
    "img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'";
  const meta = `<meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}">`;
  const themeStyle =
    `<style>:root{color-scheme:${dark ? "dark" : "light"};` +
    `--bg:${palette.bg};--surface:${palette.surface};--panel:${palette.panel};--band:${palette.band};` +
    `--fg:${palette.fg};--muted:${palette.muted};--heading:${palette.heading};` +
    `--accent:${palette.accent};--line:${palette.line};--warn:${palette.warn};` +
    `--danger:${palette.danger};--success:${palette.success};--font:${palette.font};}` +
    `html,body{margin:0;padding:12px;background:var(--bg);color:var(--fg);font:13px/1.55 var(--font);overflow-wrap:anywhere;}` +
    `a{color:var(--accent);}pre,code{font-family:var(--font);}</style>`;

  if (/<html[\s>]/i.test(fragment)) {
    if (/<head[\s>]/i.test(fragment)) {
      return fragment.replace(/<head(\s[^>]*)?>/i, (match) => `${match}${meta}${themeStyle}`);
    }
    return fragment.replace(/<html(\s[^>]*)?>/i, (match) => `${match}<head>${meta}${themeStyle}</head>`);
  }
  return `<!doctype html><html><head>${meta}${themeStyle}</head><body>${fragment}</body></html>`;
}

/** Decode a validated base64 image block into a Blob so it renders under `img-src 'self' blob:`. */
export function decodePreviewImageBlob(imageBase64: string, mediaType?: string): Blob {
  const mime = mediaType && ALLOWED_IMAGE_MIMES.has(mediaType) ? mediaType : "image/png";
  const binary = atob(imageBase64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new Blob([bytes], { type: mime });
}

export type UnifiedDiffLine = {
  kind: "hunk" | "add" | "del" | "ctx" | "meta";
  oldLine: number | null;
  newLine: number | null;
  text: string;
};

export type SplitDiffRow = {
  kind: "hunk" | "change" | "ctx";
  hunkText?: string;
  left?: { line: number | null; kind: "del" | "ctx" | "empty"; text: string };
  right?: { line: number | null; kind: "add" | "ctx" | "empty"; text: string };
};

export type DiffFileSection = {
  name: string;
  added: number;
  removed: number;
  unified: UnifiedDiffLine[];
  split: SplitDiffRow[];
};

const HUNK_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

function parseSectionLines(name: string, rawLines: string[]): DiffFileSection {
  const unified: UnifiedDiffLine[] = [];
  const split: SplitDiffRow[] = [];
  let oldNum = 0;
  let newNum = 0;
  let added = 0;
  let removed = 0;

  let pendingDel: { line: number; text: string }[] = [];
  let pendingAdd: { line: number; text: string }[] = [];

  const flushPaired = () => {
    const count = Math.max(pendingDel.length, pendingAdd.length);
    for (let i = 0; i < count; i++) {
      const del = pendingDel[i];
      const add = pendingAdd[i];
      split.push({
        kind: "change",
        left: del ? { line: del.line, kind: "del", text: del.text } : { line: null, kind: "empty", text: "" },
        right: add ? { line: add.line, kind: "add", text: add.text } : { line: null, kind: "empty", text: "" },
      });
    }
    pendingDel = [];
    pendingAdd = [];
  };

  for (const line of rawLines) {
    if (line.startsWith("diff --git ") || line.startsWith("index ") || line.startsWith("--- ") || line.startsWith("+++ ") || line.startsWith("new file ") || line.startsWith("deleted file ")) {
      continue;
    }
    const hunk = HUNK_RE.exec(line);
    if (hunk) {
      flushPaired();
      oldNum = Number(hunk[1]);
      newNum = Number(hunk[2]);
      unified.push({ kind: "hunk", oldLine: null, newLine: null, text: line });
      split.push({ kind: "hunk", hunkText: line });
      continue;
    }
    if (line.startsWith("+")) {
      const text = line.slice(1);
      added += 1;
      unified.push({ kind: "add", oldLine: null, newLine: newNum, text });
      pendingAdd.push({ line: newNum, text });
      newNum += 1;
    } else if (line.startsWith("-")) {
      const text = line.slice(1);
      removed += 1;
      unified.push({ kind: "del", oldLine: oldNum, newLine: null, text });
      pendingDel.push({ line: oldNum, text });
      oldNum += 1;
    } else if (line.startsWith(" ") || line === "") {
      flushPaired();
      const text = line.startsWith(" ") ? line.slice(1) : "";
      unified.push({ kind: "ctx", oldLine: oldNum || null, newLine: newNum || null, text });
      split.push({
        kind: "ctx",
        left: { line: oldNum || null, kind: "ctx", text },
        right: { line: newNum || null, kind: "ctx", text },
      });
      if (oldNum) oldNum += 1;
      if (newNum) newNum += 1;
    } else {
      flushPaired();
      unified.push({ kind: "meta", oldLine: null, newLine: null, text: line });
    }
  }
  flushPaired();
  return { name, added, removed, unified, split };
}

/** Parse a unified git/patch diff into per-file sections with unified and split rows. */
export function splitUnifiedDiff(patchText: string): DiffFileSection[] {
  const lines = patchText.replace(/\r\n/g, "\n").split("\n");
  if (lines.length && lines[lines.length - 1] === "") lines.pop();
  const buckets: { name: string; lines: string[] }[] = [];

  for (const line of lines) {
    if (line.startsWith("diff --git ")) {
      const match = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
      buckets.push({ name: match?.[2] ?? match?.[1] ?? "patch", lines: [line] });
      continue;
    }
    if (buckets.length === 0 && line.startsWith("+++ ")) {
      const target = line.slice(4).trim().replace(/^b\//, "");
      buckets.push({ name: target || "patch", lines: [line] });
      continue;
    }
    if (buckets.length === 0) {
      buckets.push({ name: "patch", lines: [line] });
    } else {
      const current = buckets[buckets.length - 1]!;
      if (current.name === "patch" && line.startsWith("+++ ")) {
        const target = line.slice(4).trim().replace(/^b\//, "");
        if (target && target !== "/dev/null") current.name = target;
      }
      current.lines.push(line);
    }
  }
  return buckets.map((bucket) => parseSectionLines(bucket.name, bucket.lines));
}

const BLOCK_CACHE_LIMIT = 48;
const blockCache = new Map<string, Dtos["FlowPreviewBlockResponse"]>();

export function previewCacheKey(ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">): string {
  return `${ref.projectId}/${ref.topicId}/${ref.blockId}`;
}

export function getCachedPreviewBlock(ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">): Dtos["FlowPreviewBlockResponse"] | undefined {
  return blockCache.get(previewCacheKey(ref));
}

export function setCachedPreviewBlock(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  value: Dtos["FlowPreviewBlockResponse"],
): void {
  const key = previewCacheKey(ref);
  blockCache.delete(key);
  blockCache.set(key, value);
  if (blockCache.size > BLOCK_CACHE_LIMIT) {
    const oldest = blockCache.keys().next().value;
    if (oldest !== undefined) blockCache.delete(oldest);
  }
}

export type HtmlPreviewStageHandle = {
  update(fragment: string, dark: boolean, palette: DiagramPalette): void;
  destroy(): void;
};

/**
 * Mount a sandboxed HTML preview inside `<iframe sandbox="allow-scripts" src="./assets/preview-sandbox.html">`.
 * Loading a dedicated asset URL gives the sandbox its own locked-down HTTP CSP header instead of
 * inheriting the parent app's strict `script-src 'self'; style-src 'self'` policy.
 */
export function mountHtmlPreviewStage(
  container: HTMLElement,
  options: {
    fragment: string;
    dark: boolean;
    palette: DiagramPalette;
    title: string;
    onHeight?: (height: number) => void;
  },
): HtmlPreviewStageHandle {
  let destroyed = false;
  let ready = false;
  let currentFragment = options.fragment;
  let currentDark = options.dark;
  let currentPalette = options.palette;

  const iframe = document.createElement("iframe");
  iframe.className = "preview-html-frame";
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.title = options.title;
  iframe.setAttribute("loading", "eager");

  const { port1, port2 } = new MessageChannel();

  const sendRender = () => {
    if (destroyed || !ready) return;
    port1.postMessage({
      type: "render",
      fragment: currentFragment,
      dark: currentDark,
      palette: currentPalette,
    });
  };

  port1.onmessage = ({ data }) => {
    if (destroyed || !data || typeof data !== "object") return;
    if (data.type === "ready") {
      ready = true;
      sendRender();
      return;
    }
    if (data.type === "rendered" && typeof data.height === "number" && data.height > 0) {
      options.onHeight?.(data.height);
    }
  };

  iframe.addEventListener("load", () => {
    if (!destroyed) {
      iframe.contentWindow?.postMessage("atman-preview-html", "*", [port2]);
    }
  }, { once: true });

  iframe.src = new URL("./assets/preview-sandbox.html", location.href).href;
  container.replaceChildren(iframe);

  return {
    update(fragment: string, dark: boolean, palette: DiagramPalette) {
      if (destroyed) return;
      currentFragment = fragment;
      currentDark = dark;
      currentPalette = palette;
      sendRender();
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      port1.close();
      iframe.remove();
    },
  };
}

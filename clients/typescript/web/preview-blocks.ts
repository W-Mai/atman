import { RemoteError, type Dtos, type JsonValue } from "../src/index.ts";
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

export type InteractPreviewBlock = (
  request: {
    projectId: string;
    topicId: string;
    blockId: string;
    interactionToken: string;
    action: string;
    payload: Readonly<Record<string, JsonValue>>;
    requestId?: string;
  },
  signal?: AbortSignal,
) => Promise<Dtos["FlowPreviewInteractResponse"]>;

export type PreviewControlStatus =
  | Readonly<{ state: "sending" }>
  | Readonly<{ state: "sent"; delivery: "at_boundary" | "next_turn" }>
  | Readonly<{ state: "error"; text: string }>;

export type PreviewCardInteractiveState = {
  selectedFormIdx: number;
  fieldValues: Record<string, JsonValue>;
  numberDrafts: Record<string, string>;
  controlStatuses: Record<string, PreviewControlStatus>;
  lastSubmittedAt: Record<string, number>;
};

export type PreviewFieldKind = "confirm" | "single_select" | "multi_select" | "text" | "number";

export type PreviewControlField = Readonly<{
  name: string;
  label?: string;
  kind: PreviewFieldKind;
  options: readonly string[];
  min?: number;
  max?: number;
  placeholder?: string;
  multiline?: boolean;
  defaultValue?: JsonValue;
  required: boolean;
}>;

export type PreviewControlSpec = Readonly<{
  action: string;
  label: string;
  delivery: "next_turn" | "at_boundary";
  fields: readonly PreviewControlField[];
}>;

export type PreviewWidgetTone = "neutral" | "accent" | "success" | "warn" | "error";

export type PreviewKpiItem = Readonly<{
  label: string;
  value: string;
  tone: PreviewWidgetTone;
  note?: string;
}>;

export type PreviewChecklistStatus = "pending" | "running" | "done" | "warn" | "error";

export type PreviewChecklistItem = Readonly<{
  label: string;
  status: PreviewChecklistStatus;
  note?: string;
}>;

export type PreviewWidgetSpec =
  | Readonly<{ kind: "kpi"; title?: string; items: readonly PreviewKpiItem[] }>
  | Readonly<{ kind: "progress"; label: string; value: number; max: number; tone: PreviewWidgetTone; note?: string }>
  | Readonly<{ kind: "checklist"; title?: string; items: readonly PreviewChecklistItem[] }>;

const ALLOWED_TONES = new Set<PreviewWidgetTone>(["neutral", "accent", "success", "warn", "error"]);
const ALLOWED_CHECKLIST_STATUS = new Set<PreviewChecklistStatus>(["pending", "running", "done", "warn", "error"]);

/** Extract validated declarative `widgets` (`kpi`, `progress`, `checklist`) from a `PreviewBlockDto.payload`. */
export function parseBlockWidgets(payload: Record<string, unknown> | null | undefined): PreviewWidgetSpec[] {
  if (!payload || !Array.isArray(payload.widgets)) return [];
  const out: PreviewWidgetSpec[] = [];
  for (const raw of payload.widgets.slice(0, 12)) {
    if (!raw || typeof raw !== "object") continue;
    const obj = raw as Record<string, unknown>;
    const tone = typeof obj.tone === "string" && ALLOWED_TONES.has(obj.tone as PreviewWidgetTone)
      ? (obj.tone as PreviewWidgetTone)
      : "neutral";
    if (obj.kind === "kpi" && Array.isArray(obj.items)) {
      const items: PreviewKpiItem[] = [];
      for (const entry of obj.items.slice(0, 12)) {
        if (!entry || typeof entry !== "object") continue;
        const item = entry as Record<string, unknown>;
        const label = typeof item.label === "string" ? item.label.trim() : "";
        const value = typeof item.value === "string" ? item.value.trim() : "";
        if (!label || !value) continue;
        const itemTone = typeof item.tone === "string" && ALLOWED_TONES.has(item.tone as PreviewWidgetTone)
          ? (item.tone as PreviewWidgetTone)
          : "neutral";
        const note = typeof item.note === "string" && item.note.trim() ? item.note.trim() : undefined;
        items.push({ label, value, tone: itemTone, ...(note ? { note } : {}) });
      }
      if (items.length > 0) {
        const title = typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : undefined;
        out.push({ kind: "kpi", ...(title ? { title } : {}), items });
      }
    } else if (obj.kind === "progress") {
      const rawLabel = typeof obj.label === "string" ? obj.label.trim() : "";
      const rawTitle = typeof obj.title === "string" ? obj.title.trim() : "";
      const label = rawLabel || rawTitle;
      const value = typeof obj.value === "number" && Number.isFinite(obj.value) && obj.value >= 0 ? obj.value : undefined;
      const max = typeof obj.max === "number" && Number.isFinite(obj.max) && obj.max > 0 ? obj.max : 100;
      if (label && value !== undefined) {
        const note = typeof obj.note === "string" && obj.note.trim() ? obj.note.trim() : undefined;
        out.push({ kind: "progress", label, value, max, tone, ...(note ? { note } : {}) });
      }
    } else if (obj.kind === "checklist" && Array.isArray(obj.items)) {
      const items: PreviewChecklistItem[] = [];
      for (const entry of obj.items.slice(0, 12)) {
        if (!entry || typeof entry !== "object") continue;
        const item = entry as Record<string, unknown>;
        const label = typeof item.label === "string" ? item.label.trim() : "";
        if (!label) continue;
        const status = typeof item.status === "string" && ALLOWED_CHECKLIST_STATUS.has(item.status as PreviewChecklistStatus)
          ? (item.status as PreviewChecklistStatus)
          : "pending";
        const note = typeof item.note === "string" && item.note.trim() ? item.note.trim() : undefined;
        items.push({ label, status, ...(note ? { note } : {}) });
      }
      if (items.length > 0) {
        const title = typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : undefined;
        out.push({ kind: "checklist", ...(title ? { title } : {}), items });
      }
    }
  }
  return out;
}

const VALID_ID = /^[A-Za-z0-9_-]{1,128}$/;
const VALID_ACTION = /^[A-Za-z0-9_.-]{1,64}$/;
const ALLOWED_FIELD_KINDS = new Set<PreviewFieldKind>(["confirm", "single_select", "multi_select", "text", "number"]);

/** Extract validated declarative `controls` from a `PreviewBlockDto.payload`. */
export function parseBlockControls(payload: Record<string, unknown> | null | undefined): PreviewControlSpec[] {
  if (!payload || !Array.isArray(payload.controls)) return [];
  const specs: PreviewControlSpec[] = [];
  const seenActions = new Set<string>();
  for (const raw of payload.controls) {
    if (!raw || typeof raw !== "object") continue;
    const item = raw as Record<string, unknown>;
    const action = typeof item.action === "string" ? item.action.trim() : "";
    const label = typeof item.label === "string" ? item.label.trim() : "";
    if (!VALID_ACTION.test(action) || !label || seenActions.has(action)) continue;
    seenActions.add(action);
    const delivery = item.delivery === "at_boundary" ? "at_boundary" : "next_turn";
    const fields: PreviewControlField[] = [];
    const seenFields = new Set<string>();
    if (Array.isArray(item.fields)) {
      for (const rawField of item.fields) {
        if (!rawField || typeof rawField !== "object") continue;
        const f = rawField as Record<string, unknown>;
        const name = typeof f.name === "string" ? f.name.trim() : "";
        const kind = typeof f.kind === "string" && ALLOWED_FIELD_KINDS.has(f.kind as PreviewFieldKind)
          ? (f.kind as PreviewFieldKind)
          : undefined;
        if (!VALID_ACTION.test(name) || !kind || seenFields.has(name)) continue;
        seenFields.add(name);
        const options = Array.isArray(f.options)
          ? Array.from(new Set(f.options.filter((opt): opt is string => typeof opt === "string" && opt.length > 0)))
          : [];
        if ((kind === "single_select" || kind === "multi_select") && options.length === 0) continue;
        const min = typeof f.min === "number" && Number.isFinite(f.min) ? f.min : undefined;
        const max = typeof f.max === "number" && Number.isFinite(f.max) ? f.max : undefined;
        const placeholder = typeof f.placeholder === "string" && f.placeholder.trim()
          ? f.placeholder.trim()
          : undefined;
        const multiline = f.multiline === true;
        const fieldLabel = typeof f.prompt === "string" && f.prompt.trim()
          ? f.prompt.trim()
          : typeof f.label === "string" && f.label.trim()
            ? f.label.trim()
            : undefined;
        fields.push({
          name,
          ...(fieldLabel ? { label: fieldLabel } : {}),
          kind,
          options,
          ...(min !== undefined ? { min } : {}),
          ...(max !== undefined ? { max } : {}),
          ...(placeholder ? { placeholder } : {}),
          ...(multiline ? { multiline: true } : {}),
          ...(f.default !== undefined ? { defaultValue: f.default as JsonValue } : {}),
          required: f.required !== false,
        });
      }
    }
    specs.push({ action, label, delivery, fields });
  }
  return specs;
}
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

export function previewCacheKey(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  scope?: string,
): string {
  const base = `${ref.projectId}/${ref.topicId}/${ref.blockId}`;
  return scope ? `${scope}::${base}` : base;
}

export function getCachedPreviewBlock(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  scope?: string,
): Dtos["FlowPreviewBlockResponse"] | undefined {
  return blockCache.get(previewCacheKey(ref, scope));
}

export function setCachedPreviewBlock(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  value: Dtos["FlowPreviewBlockResponse"],
  scope?: string,
): void {
  const key = previewCacheKey(ref, scope);
  blockCache.delete(key);
  blockCache.set(key, value);
  if (blockCache.size > BLOCK_CACHE_LIMIT) {
    const oldest = blockCache.keys().next().value;
    if (oldest !== undefined) blockCache.delete(oldest);
  }
}

export function invalidateCachedPreviewBlock(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  scope?: string,
): void {
  if (scope !== undefined) {
    blockCache.delete(previewCacheKey(ref, scope));
    return;
  }
  const suffix = `${ref.projectId}/${ref.topicId}/${ref.blockId}`;
  for (const key of Array.from(blockCache.keys())) {
    if (key === suffix || key.endsWith(`::${suffix}`)) {
      blockCache.delete(key);
    }
  }
}

/** Compute a sensible numeric step for bounded/unbounded number fields (parity with TUI `inline_widget.rs`). */
export function smartNumberStep(min?: number, max?: number): number {
  if (min !== undefined && max !== undefined && Number.isFinite(min) && Number.isFinite(max)) {
    const span = Math.abs(max - min);
    if (span <= 2) return 0.1;
    if (span <= 20) {
      if (Math.abs(min - Math.trunc(min)) < 1e-9 && Math.abs(max - Math.trunc(max)) < 1e-9) {
        return 1;
      }
      return 0.5;
    }
    if (span <= 100) return 1;
    if (span <= 1000) return 10;
    return Math.max(1, Math.round(span / 20));
  }
  return 1;
}

/**
 * Identify small non-negative whole-integer scales (2..=10 steps with step == 1, e.g. 1..=5, 0..=9)
 * that render as directly clickable discrete rating pips (parity with TUI `inline_widget.rs`).
 */
export function discreteIntegerScale(
  min?: number,
  max?: number,
): Readonly<{ lo: number; count: number }> | undefined {
  if (min === undefined || max === undefined) return undefined;
  if (!Number.isFinite(min) || !Number.isFinite(max) || min < 0) return undefined;
  if (Math.abs(min - Math.trunc(min)) >= 1e-9 || Math.abs(max - Math.trunc(max)) >= 1e-9) return undefined;
  if (Math.abs(smartNumberStep(min, max) - 1) >= 1e-9) return undefined;
  if (Math.abs(min) > Number.MAX_SAFE_INTEGER || Math.abs(max) > Number.MAX_SAFE_INTEGER) return undefined;
  const lo = Math.round(min);
  const hi = Math.round(max);
  if (lo < 0) return undefined;
  const count = hi - lo + 1;
  return count >= 2 && count <= 10 ? { lo, count } : undefined;
}

/** Format a finite number concisely without floating-point drift noise. */
export function formatNumberDisplay(value: number): string {
  if (!Number.isFinite(value)) return "";
  if (Math.abs(value - Math.round(value)) < 1e-6) {
    return String(Math.round(value));
  }
  return value.toFixed(2).replace(/0+$/, "").replace(/\.$/, "");
}

/** Validate and normalize a control field's default value against its kind, options, and bounds. */
export function defaultPreviewFieldValue(field: PreviewControlField): JsonValue | undefined {
  switch (field.kind) {
    case "confirm":
      return typeof field.defaultValue === "boolean" ? field.defaultValue : false;
    case "single_select":
      if (typeof field.defaultValue === "string" && field.options.includes(field.defaultValue)) {
        return field.defaultValue;
      }
      return field.required ? (field.options[0] ?? "") : "";
    case "multi_select": {
      if (!Array.isArray(field.defaultValue)) return [];
      const valid: string[] = [];
      for (const item of field.defaultValue) {
        if (typeof item === "string" && field.options.includes(item) && !valid.includes(item)) {
          valid.push(item);
          if (field.max !== undefined && valid.length >= field.max) break;
        }
      }
      return valid;
    }
    case "number": {
      const clamp = (raw: number): number => {
        let val = raw;
        if (field.min !== undefined && val < field.min) val = field.min;
        if (field.max !== undefined && val > field.max) val = field.max;
        if (discreteIntegerScale(field.min, field.max)) return Math.round(val);
        return val;
      };
      if (typeof field.defaultValue === "number" && Number.isFinite(field.defaultValue)) {
        return clamp(field.defaultValue);
      }
      if (!field.required) return undefined;
      return clamp(field.min ?? 0);
    }
    case "text":
      return typeof field.defaultValue === "string" ? field.defaultValue : "";
  }
}

export function isStalePreviewTokenError(err: unknown): boolean {
  if (!(err instanceof RemoteError)) return false;
  const msg = err.message.toLowerCase();
  return msg.includes("capability token") || msg.includes("interaction_token");
}

/**
 * Send one preview interaction with a stable `requestId` so a stale-token refresh retry
 * reuses the exact same idempotency key.
 */
export async function interactPreviewWithRefresh(options: {
  target: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">;
  scope?: string | undefined;
  interactionToken: string;
  action: string;
  payload: Readonly<Record<string, JsonValue>>;
  interact: InteractPreviewBlock;
  read: ReadPreviewBlock;
  onRefreshed?: (refreshed: Dtos["FlowPreviewBlockResponse"]) => void;
  isAlive?: () => boolean;
  createRefreshSignal?: () => AbortSignal;
  requestId?: string;
}): Promise<Dtos["FlowPreviewInteractResponse"]> {
  const requestId = options.requestId ?? crypto.randomUUID();
  try {
    return await options.interact({
      projectId: options.target.projectId,
      topicId: options.target.topicId,
      blockId: options.target.blockId,
      interactionToken: options.interactionToken,
      action: options.action,
      payload: options.payload,
      requestId,
    });
  } catch (err) {
    const alive = options.isAlive ? options.isAlive() : true;
    if (!isStalePreviewTokenError(err) || !alive) throw err;
    invalidateCachedPreviewBlock(options.target, options.scope);
    const signal = options.createRefreshSignal?.() ?? new AbortController().signal;
    const refreshed = await options.read(
      options.target.projectId,
      options.target.topicId,
      options.target.blockId,
      signal,
    );
    if ((options.isAlive && !options.isAlive()) || signal.aborted) throw err;
    setCachedPreviewBlock(options.target, refreshed, options.scope);
    options.onRefreshed?.(refreshed);
    if (!refreshed.interaction_token) throw err;
    return await options.interact({
      projectId: options.target.projectId,
      topicId: options.target.topicId,
      blockId: options.target.blockId,
      interactionToken: refreshed.interaction_token,
      action: options.action,
      payload: options.payload,
      requestId,
    }, signal);
  }
}

export function clearPreviewBlockCache(): void {
  blockCache.clear();
  interactiveStateCache.clear();
}

const INTERACTIVE_STATE_CACHE_LIMIT = 64;
const interactiveStateCache = new Map<string, PreviewCardInteractiveState>();

export function previewInteractiveStateKey(
  ref: Pick<PreviewBlockRef, "projectId" | "topicId" | "blockId">,
  scope?: string,
): string {
  const base = `${ref.projectId}:${ref.topicId}:${ref.blockId}`;
  return scope ? `${scope}::${base}` : base;
}

export function getPreviewInteractiveState(key: string): PreviewCardInteractiveState | undefined {
  const existing = interactiveStateCache.get(key);
  if (!existing) return undefined;
  interactiveStateCache.delete(key);
  interactiveStateCache.set(key, existing);
  return existing;
}

export function setPreviewInteractiveState(key: string, state: PreviewCardInteractiveState): void {
  interactiveStateCache.delete(key);
  interactiveStateCache.set(key, state);
  if (interactiveStateCache.size > INTERACTIVE_STATE_CACHE_LIMIT) {
    const oldest = interactiveStateCache.keys().next().value;
    if (oldest !== undefined) interactiveStateCache.delete(oldest);
  }
}

export function clearPreviewInteractiveStateCache(): void {
  interactiveStateCache.clear();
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
    onInteract?: (action: string, payload: Record<string, JsonValue>) => Promise<unknown>;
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
      return;
    }
    if (data.type === "interact") {
      const reqId = typeof data.reqId === "string" || typeof data.reqId === "number" ? data.reqId : "";
      const action = typeof data.action === "string" ? data.action : "";
      const payload = data.payload && typeof data.payload === "object" && !Array.isArray(data.payload)
        ? (data.payload as Record<string, JsonValue>)
        : {};
      if (!options.onInteract) {
        port1.postMessage({
          type: "interact_ack",
          reqId,
          ok: false,
          error: "Interactive controls are only active inline inside a live session conversation.",
        });
        return;
      }
      void options.onInteract(action, payload).then(
        (result) => {
          if (!destroyed) {
            port1.postMessage({ type: "interact_ack", reqId, ok: true, result });
          }
        },
        (err: unknown) => {
          if (!destroyed) {
            const message = err instanceof Error && err.message ? err.message : "Preview interaction rejected.";
            port1.postMessage({ type: "interact_ack", reqId, ok: false, error: message });
          }
        },
      );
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

import type { Dtos } from "../src/index.ts";

/** A file a media tool saved, as the tool result names it. */
export type MediaFile = Readonly<{ name: string; mime: string; bytes: number }>;
export type ReadMedia = (name: string, offset: number, length: number, signal: AbortSignal) => Promise<Dtos["FlowMediaChunk"]>;

const TOOLS = new Set(["image.generate", "audio.generate", "video.generate"]);
const TYPES: Readonly<Record<string, string>> = {
  png: "image/png", jpg: "image/jpeg", gif: "image/gif", webp: "image/webp",
  mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", aac: "audio/aac", flac: "audio/flac",
  mp4: "video/mp4", webm: "video/webm", mov: "video/quicktime",
};
/** The same limit and formats as an image in the conversation. */
export const INLINE_IMAGE_BYTES = 4 * 1024 * 1024;
const INLINE_IMAGES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);
const CHUNK = 1024 * 1024;
/** A download is held in memory until it is saved, so it is bounded. */
export const DOWNLOAD_BYTES = 300 * 1024 * 1024;

/**
 * The files of a media result. Only a name the tools make and the type its extension stands for are
 * kept: the daemon refuses any other name, and a path or type from the result is never trusted.
 */
export function mediaFiles(tool: string | undefined, preview: string | null | undefined): MediaFile[] {
  if (!tool || !TOOLS.has(tool) || !preview) return [];
  let parsed: unknown;
  try { parsed = JSON.parse(preview); } catch { return []; }
  const files = (parsed as { files?: unknown } | null)?.files;
  if (!Array.isArray(files)) return [];
  const out: MediaFile[] = [];
  for (const file of files) {
    const path = (file as { path?: unknown } | null)?.path;
    const bytes = (file as { bytes?: unknown } | null)?.bytes;
    if (typeof path !== "string" || typeof bytes !== "number" || !Number.isSafeInteger(bytes) || bytes < 0) continue;
    const name = path.slice(path.lastIndexOf("/") + 1);
    const match = /^[0-9a-f]{32}\.([a-z0-9]{2,4})$/.exec(name);
    const mime = match ? TYPES[match[1]!] : undefined;
    if (mime) out.push({ name, mime, bytes });
  }
  return out;
}

/** Shown in the page as a picture: a format the page can draw, and small enough to fetch on sight. */
export const isInlineImage = (file: MediaFile) => INLINE_IMAGES.has(file.mime) && file.bytes <= INLINE_IMAGE_BYTES;

/** Read every chunk of a file. A file that changed size while it was read is an error, not a short file. */
export async function readMediaBlob(read: ReadMedia, file: MediaFile, signal: AbortSignal,
  progress?: (done: number) => void): Promise<Blob> {
  if (file.bytes > DOWNLOAD_BYTES) throw new Error("This file is too large to download here.");
  const parts: Uint8Array<ArrayBuffer>[] = [];
  let offset = 0;
  while (offset < file.bytes) {
    signal.throwIfAborted();
    const chunk = await read(file.name, offset, CHUNK, signal);
    signal.throwIfAborted();
    const decoded = atob(chunk.data_base64);
    if (chunk.size !== file.bytes || chunk.offset !== offset || decoded.length === 0 || offset + decoded.length > file.bytes)
      throw new Error("The saved file changed.");
    const bytes = new Uint8Array(decoded.length);
    for (let index = 0; index < decoded.length; index++) bytes[index] = decoded.charCodeAt(index);
    parts.push(bytes);
    offset += decoded.length;
    progress?.(offset);
    if (chunk.eof && offset !== file.bytes) throw new Error("The saved file changed.");
  }
  return new Blob(parts, { type: file.mime });
}

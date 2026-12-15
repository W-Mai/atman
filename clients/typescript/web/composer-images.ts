import type { Dtos } from "../src/index.ts";
import type { DraftAttachments } from "./tab-drafts.ts";

export const imageMimeTypes = "image/png,image/jpeg,image/gif,image/webp";
const imageExtension = /\.(png|jpe?g|gif|webp)$/i;
const isImageFile = (file: File): boolean =>
  file.type.startsWith("image/") || (!file.type && Boolean(file.name && imageExtension.test(file.name)));
export const maxImages = 16;
// /rpc extracts a String with a 2 MiB body limit. Leave room for the envelope and history head.
const userContentLimit = 2 * 1024 * 1024 - 4 * 1024;
const deviceContentLimit = 256 * 1024 - 4 * 1024;
const maxSourceBytes = 20 * 1024 * 1024;
export const imageSizeMessage = "Message and attachments exceed the Web upload limit (2 MiB encoded).";
export const deviceImageSizeMessage = "Message and attachments exceed the paired-device upload limit (256 KiB encoded).";
const encoder = new TextEncoder();

function jsonSize(value: unknown): number {
  return encoder.encode(JSON.stringify(value)).length;
}

export function fitsImageSubmission(text: string, attachments: DraftAttachments, device = false): boolean {
  return jsonSize({ text, ...attachments }) <= (device ? deviceContentLimit : userContentLimit);
}

export function clipboardImages(clipboard: DataTransfer): File[] {
  const items = Array.from(clipboard.items).flatMap((item) => {
    const file = item.kind === "file" && (item.type.startsWith("image/") || !item.type) ? item.getAsFile() : null;
    return file && isImageFile(file) ? [file] : [];
  });
  return items.length ? items : Array.from(clipboard.files).filter(isImageFile);
}

function startsWith(bytes: Uint8Array, prefix: readonly number[], offset = 0): boolean {
  return prefix.every((byte, index) => bytes[index + offset] === byte);
}

function format(bytes: Uint8Array): string | undefined {
  if (startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return "png";
  if (startsWith(bytes, [0xff, 0xd8, 0xff])) return "jpg";
  if (startsWith(bytes, [0x47, 0x49, 0x46, 0x38]) && (bytes[4] === 0x37 || bytes[4] === 0x39) && bytes[5] === 0x61) return "gif";
  if (startsWith(bytes, [0x52, 0x49, 0x46, 0x46]) && startsWith(bytes, [0x57, 0x45, 0x42, 0x50], 8)) return "webp";
}

function base64(bytes: Uint8Array): string {
  let encoded = "";
  // Every complete chunk ends on a base64 group boundary.
  const chunk = 24 * 1024;
  for (let start = 0; start < bytes.length; start += chunk) {
    encoded += btoa(String.fromCharCode(...bytes.subarray(start, start + chunk)));
  }
  return encoded;
}

function encodedSize(bytes: number): number {
  return Math.ceil(bytes / 3) * 4;
}

async function resizePhoto(file: File, extension: string, budget: number, stillCurrent: () => boolean, limitMessage: string): Promise<Uint8Array | undefined> {
  if (file.size > maxSourceBytes || budget <= 0) throw new Error(limitMessage);
  const url = URL.createObjectURL(file);
  try {
    const image = new Image();
    image.src = url;
    await image.decode();
    const canvas = document.createElement("canvas");
    const context = canvas.getContext("2d");
    if (!context) throw new Error("Could not resize the selected image.");
    const mime = extension === "jpg" ? "image/jpeg" : "image/png";
    let scale = Math.min(1, 1440 / Math.max(image.naturalWidth, image.naturalHeight));
    for (let attempt = 0; attempt < 8; attempt++, scale *= 0.7) {
      if (!stillCurrent()) return;
      canvas.width = Math.max(1, Math.floor(scale * image.naturalWidth));
      canvas.height = Math.max(1, Math.floor(scale * image.naturalHeight));
      context.drawImage(image, 0, 0, canvas.width, canvas.height);
      const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, mime, 0.84));
      if (blob && encodedSize(blob.size) <= budget) return new Uint8Array(await blob.arrayBuffer());
    }
    throw new Error(limitMessage);
  } finally {
    URL.revokeObjectURL(url);
  }
}

export async function readComposerImages(
  files: readonly File[], existing: readonly Dtos["InlineImage"][], stillCurrent: () => boolean,
  deviceDraft?: { text: string; quote: string | undefined },
): Promise<Dtos["InlineImage"][]> {
  if (files.length + existing.length > maxImages) throw new Error(`Attach up to ${maxImages} images.`);
  const limitMessage = deviceDraft ? deviceImageSizeMessage : imageSizeMessage;

  const sources: { file: File; name: string; extension: string; canResize: boolean; size: number }[] = [];
  for (const file of files) {
    if (!stillCurrent()) return [];
    const extension = format(new Uint8Array(await file.slice(0, 12).arrayBuffer()));
    if (!extension) throw new Error("Choose a PNG, JPEG, GIF, or WebP image.");
    const name = Array.from(file.name.replace(/[\u0000-\u001f\u007f]/g, "")).slice(0, 128).join("");
    sources.push({ file, name: name || `Image.${extension}`, extension,
      canResize: extension === "jpg" || extension === "png", size: encodedSize(file.size) });
  }

  let budget = Infinity;
  let resizable = 0;
  const maxBytes = deviceDraft
    ? deviceContentLimit - jsonSize({ ...deviceDraft, images: existing })
    : userContentLimit - existing.reduce((size, image) => size + image.data_base64.length, 0);
  budget = maxBytes;
  for (const { name, size, canResize } of sources) {
    if (deviceDraft) budget -= jsonSize({ name, data_base64: "" }) + 1;
    if (canResize) resizable++;
    else budget -= size;
  }
  if (budget < 0 || (!resizable && sources.reduce((sum, s) => sum + s.size, 0) > budget)) throw new Error(limitMessage);
  if (sources.reduce((size, source) => size + (source.canResize ? source.size : 0), 0) <= budget) budget = Infinity;

  const images: Dtos["InlineImage"][] = [];
  for (const { file, name, extension, canResize, size } of sources) {
    if (!stillCurrent()) return [];
    const allowance = canResize && resizable ? Math.floor(budget / resizable) : Infinity;
    const bytes = size > allowance
      ? await resizePhoto(file, extension, allowance, stillCurrent, limitMessage)
      : new Uint8Array(await file.arrayBuffer());
    if (!bytes || !stillCurrent()) return [];
    if (canResize && resizable) {
      budget -= encodedSize(bytes.length);
      resizable--;
    }
    images.push({ name, data_base64: base64(bytes) });
  }
  return images;
}

/** The media type of a base64 image by its first bytes: the formats `format` accepts. */
export function imageMime(base64Data: string): string {
  return base64Data.startsWith("iVBOR") ? "image/png" : base64Data.startsWith("/9j/") ? "image/jpeg"
    : base64Data.startsWith("R0lGOD") ? "image/gif" : base64Data.startsWith("UklGR") ? "image/webp" : "image/png";
}

/** A source for `<img>` that needs no cleanup, unlike an object URL. */
export const imageDataUrl = (image: Dtos["InlineImage"]): string => `data:${imageMime(image.data_base64)};base64,${image.data_base64}`;

export function imageByteSize(base64Data: string): number {
  const padding = base64Data.endsWith("==") ? 2 : base64Data.endsWith("=") ? 1 : 0;
  return Math.max(0, Math.floor(base64Data.length * 3 / 4) - padding);
}

/** 512 B, 84 KB, 1.4 MB: the unit stays quiet and short, like the terminal's counts. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** The dropped files that are images; a drag of text or links carries none. */
export const droppedImages = (transfer: DataTransfer): File[] =>
  Array.from(transfer.files).filter(isImageFile);

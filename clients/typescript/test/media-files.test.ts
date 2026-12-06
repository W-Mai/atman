import { expect, test } from "bun:test";
import { INLINE_IMAGE_BYTES, isInlineImage, mediaFiles, readMediaBlob, type MediaFile, type ReadMedia } from "../web/media-files.ts";

const HEX = "0123456789abcdef0123456789abcdef";
const result = (files: unknown[]) => JSON.stringify({ kind: "image", files });

test("only files the tools name, of the types their extension stands for, are offered", () => {
  const good = { path: `/s/flows/f/media/${HEX}.png`, bytes: 10 };
  expect(mediaFiles("image.generate", result([good]))).toEqual([{ name: `${HEX}.png`, mime: "image/png", bytes: 10 }]);
  expect(mediaFiles("video.generate", result([{ path: `/m/${HEX}.mp4`, bytes: 5 }]))[0]!.mime).toBe("video/mp4");
  const bad = [
    { path: `/m/${HEX}.exe`, bytes: 1 }, { path: "/m/usage.json", bytes: 1 }, { path: `/m/../${HEX.toUpperCase()}.png`, bytes: 1 },
    { path: `/m/${HEX}.png`, bytes: -1 }, { path: `/m/${HEX}.png`, bytes: 1.5 }, { path: 3, bytes: 1 }, { bytes: 1 },
  ];
  expect(mediaFiles("image.generate", result(bad))).toEqual([]);
  // Another tool's result, a failed JSON parse and a result with no files give nothing.
  expect(mediaFiles("fs.read", result([good]))).toEqual([]);
  expect(mediaFiles("image.generate", "not json")).toEqual([]);
  expect(mediaFiles("video.generate", JSON.stringify({ kind: "video", status: "running" }))).toEqual([]);
  expect(mediaFiles(undefined, result([good]))).toEqual([]);
});

test("a picture is drawn in the page only in a format and size the conversation already allows", () => {
  const file = (mime: string, bytes: number): MediaFile => ({ name: `${HEX}.x`, mime, bytes });
  expect(isInlineImage(file("image/png", INLINE_IMAGE_BYTES))).toBe(true);
  expect(isInlineImage(file("image/png", INLINE_IMAGE_BYTES + 1))).toBe(false);
  expect(isInlineImage(file("audio/mpeg", 10))).toBe(false);
  expect(isInlineImage(file("video/mp4", 10))).toBe(false);
});

const encode = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));

function reader(content: Uint8Array, size = content.length): { read: ReadMedia; calls: number[] } {
  const calls: number[] = [];
  const read: ReadMedia = async (name, offset, length) => {
    calls.push(offset);
    const slice = content.slice(offset, offset + Math.min(length, 4));
    return {
      flow: { session_id: "s", instance_id: "i" }, name, mime: "image/png", size, offset,
      data_base64: encode(slice), eof: offset + slice.length >= content.length,
    } as never;
  };
  return { read, calls };
}

test("the chunks are joined in order and the blob has the type of the file", async () => {
  const content = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
  const { read, calls } = reader(content);
  const seen: number[] = [];
  const blob = await readMediaBlob(read, { name: `${HEX}.png`, mime: "image/png", bytes: 10 }, new AbortController().signal, done => seen.push(done));
  expect(blob.type).toBe("image/png");
  expect(new Uint8Array(await blob.arrayBuffer())).toEqual(content);
  expect(calls).toEqual([0, 4, 8]);
  expect(seen).toEqual([4, 8, 10]);
});

test("a file that changed size, or is too large to hold, is an error and not a short file", async () => {
  const content = new Uint8Array([1, 2, 3, 4, 5, 6]);
  const file: MediaFile = { name: `${HEX}.png`, mime: "image/png", bytes: 6 };
  let failure = "";
  await readMediaBlob(reader(content, 7).read, file, new AbortController().signal).catch(error => { failure = String(error); });
  expect(failure).toContain("changed");
  failure = "";
  await readMediaBlob(reader(content).read, { ...file, bytes: 400 * 1024 * 1024 }, new AbortController().signal).catch(error => { failure = String(error); });
  expect(failure).toContain("too large");
  const stopped = new AbortController();
  stopped.abort();
  failure = "";
  const idle = reader(content);
  await readMediaBlob(idle.read, file, stopped.signal).catch(error => { failure = String(error); });
  // Nothing is requested for a download that was already stopped.
  expect(failure).not.toBe("");
  expect(idle.calls).toEqual([]);
});

test("a chunk from the wrong place in the file is an error", async () => {
  const content = new Uint8Array([1, 2, 3, 4, 5, 6]);
  const skewed: ReadMedia = async (name, offset) => ({
    flow: { session_id: "s", instance_id: "i" }, name, mime: "image/png", size: 4, offset: offset + 1,
    data_base64: encode(content.slice(0, 4)), eof: true,
  } as never);
  let failure = "";
  await readMediaBlob(skewed, { name: `${HEX}.png`, mime: "image/png", bytes: 4 }, new AbortController().signal)
    .catch(error => { failure = String(error); });
  expect(failure).toContain("changed");
});

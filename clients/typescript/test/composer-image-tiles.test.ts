import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { clipboardImages, droppedImages, formatBytes, imageByteSize, imageDataUrl, imageMime } from "../web/composer-images.ts";

const read = (path: string) => readFileSync(new URL(`../web/${path}`, import.meta.url), "utf8");

test("the media type comes from the first bytes of the base64 body", () => {
  expect([imageMime("iVBORw0KGgo="), imageMime("/9j/4AAQ"), imageMime("R0lGODlhAQ"), imageMime("UklGRiQ")])
    .toEqual(["image/png", "image/jpeg", "image/gif", "image/webp"]);
  expect(imageDataUrl({ name: "a.png", data_base64: "iVBORw0KGgo=" })).toBe("data:image/png;base64,iVBORw0KGgo=");
});

test("a tile shows the decoded size with a short unit", () => {
  expect(imageByteSize("QUJD")).toBe(3);
  expect(imageByteSize("QUI=")).toBe(2);
  expect(imageByteSize("QQ==")).toBe(1);
  expect([0, 512, 84 * 1024, 1.4 * 1024 * 1024].map(formatBytes)).toEqual(["0 B", "512 B", "84 KB", "1.4 MB"]);
});

test("a drop keeps image files and recognizes image extensions when MIME type is empty", () => {
  const png = { type: "image/png" } as File;
  const emptyMimeJpg = { type: "", name: "Screenshot.JPG" } as File;
  const emptyMimeDoc = { type: "", name: "notes.txt" } as File;
  const textWithPngName = { type: "text/plain", name: "fake.png" } as File;
  expect(droppedImages({ files: [textWithPngName, emptyMimeDoc, png, emptyMimeJpg] } as unknown as DataTransfer)).toEqual([png, emptyMimeJpg]);
  expect(clipboardImages({ items: [], files: [textWithPngName, emptyMimeJpg] } as unknown as DataTransfer)).toEqual([emptyMimeJpg]);
  expect(droppedImages({ files: [textWithPngName] } as unknown as DataTransfer)).toEqual([]);
});

test("paste, drop and the file picker feed one list, and each tile is reachable and removable by keyboard", () => {
  const composer = read("ConsoleComposer.svelte");
  // Paste, drop and the picker each end in attach(), which reads the files into the draft's one image list.
  expect(composer.match(/void attach\(/g)?.length).toBe(3);
  expect(composer).toContain("ondrop={drop}");
  // A tile is two real buttons: enlarge (the thumbnail and its text) and remove.
  expect(composer).toContain('class="tile-open"');
  expect(composer).toContain('aria-label={"Enlarge " + name}');
  expect(composer).toContain('aria-label={"Remove " + name}');
  expect(composer).not.toContain("tabindex=\"-1\" class=\"image-tile");
  expect(read("ImageZoom.svelte")).toContain("showModal()");
});

test("a sent image is a tile of the same shape that loads its thumbnail when it scrolls into view", () => {
  const sent = read("ConversationImage.svelte");
  expect(sent).toContain('class="image-tile"');
  expect(sent).toContain("IntersectionObserver");
  expect(sent).toContain('aria-label="Enlarge image"');
});

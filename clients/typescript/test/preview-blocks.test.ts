import { expect, test } from "bun:test";
import { readDiagramPalette } from "../web/diagram-renderer.ts";
import {
  decodePreviewImageBlob,
  getCachedPreviewBlock,
  parseBlockControls,
  previewBlockRef,
  setCachedPreviewBlock,
  splitUnifiedDiff,
  wrapSandboxedHtml,
} from "../web/preview-blocks.ts";

test("previewBlockRef validates preview.push receipts and rejects unsafe IDs or unrelated tools", () => {
  const valid = JSON.stringify({
    status: "ok",
    project_id: "atman-1234abcd",
    topic_id: "arch-notes",
    block_id: "blk_019abc",
    title: "Architecture",
    kind: "markdown",
    url: "http://127.0.0.1:65097/p/atman-1234abcd/t/arch-notes#blk_019abc",
  });
  expect(previewBlockRef("preview.push", valid)).toEqual({
    projectId: "atman-1234abcd",
    topicId: "arch-notes",
    blockId: "blk_019abc",
    title: "Architecture",
    kind: "markdown",
    url: "http://127.0.0.1:65097/p/atman-1234abcd/t/arch-notes#blk_019abc",
  });
  expect(previewBlockRef(undefined, valid)?.blockId).toBe("blk_019abc");
  expect(previewBlockRef("fs.read", valid)).toBeUndefined();
  expect(previewBlockRef("preview.push", JSON.stringify({ status: "unavailable" }))).toBeUndefined();
  expect(
    previewBlockRef(
      "preview.push",
      JSON.stringify({ status: "ok", project_id: "../etc", topic_id: "a", block_id: "b" }),
    ),
  ).toBeUndefined();
});

test("wrapSandboxedHtml always injects locked-down CSP metadata for partial and full HTML documents", () => {
  const palette = readDiagramPalette(true);
  const partial = wrapSandboxedHtml("<div>Hello</div><script>console.log(1)</script>", true, palette);
  expect(partial).toContain("Content-Security-Policy");
  expect(partial).toContain("connect-src 'none'");
  expect(partial).toContain("frame-src 'none'");
  expect(partial).toContain("form-action 'none'");
  expect(partial).toContain("<div>Hello</div>");

  const full = wrapSandboxedHtml("<!doctype html><html><head><title>Doc</title></head><body>Hi</body></html>", false, palette);
  expect(full).toContain("<head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\"");
  expect(full).toContain("<title>Doc</title>");
});

test("splitUnifiedDiff parses multi-file patches into unified and split views with accurate counts", () => {
  const patch = [
    "diff --git a/src/a.ts b/src/a.ts",
    "--- a/src/a.ts",
    "+++ b/src/a.ts",
    "@@ -1,3 +1,3 @@",
    " const x = 1;",
    "-const y = 2;",
    "+const y = 3;",
    " export { x, y };",
    "diff --git a/src/b.ts b/src/b.ts",
    "--- a/src/b.ts",
    "+++ b/src/b.ts",
    "@@ -1,1 +1,2 @@",
    " export const ok = true;",
    "+export const version = 2;",
  ].join("\n");

  const files = splitUnifiedDiff(patch);
  expect(files).toHaveLength(2);
  expect(files[0]!.name).toBe("src/a.ts");
  expect(files[0]!.added).toBe(1);
  expect(files[0]!.removed).toBe(1);
  const changedSplit = files[0]!.split.find((row) => row.kind === "change");
  expect(changedSplit?.left).toEqual({ line: 2, kind: "del", text: "const y = 2;" });
  expect(changedSplit?.right).toEqual({ line: 2, kind: "add", text: "const y = 3;" });

  expect(files[1]!.name).toBe("src/b.ts");
  expect(files[1]!.added).toBe(1);
  expect(files[1]!.removed).toBe(0);
});

test("decodePreviewImageBlob enforces safe image MIME types and cache round-trips cleanly", () => {
  const blob = decodePreviewImageBlob("iVBORw0KGgo=", "image/webp");
  expect(blob.type).toBe("image/webp");
  const fallback = decodePreviewImageBlob("iVBORw0KGgo=", "image/svg+xml");
  expect(fallback.type).toBe("image/png");

  const ref = { projectId: "p1", topicId: "t1", blockId: "b1" };
  const sample = {
    flow: { session_id: "00000000-0000-0000-0000-000000000001", instance_id: "00000000-0000-0000-0000-000000000002" },
    project_id: "p1",
    project_name: "demo",
    topic_id: "t1",
    topic_title: "Demo",
    block: { id: "b1", created_at: "2026-01-01T00:00:00Z", kind: "markdown", payload: { content: "hi" } },
  };
  setCachedPreviewBlock(ref, sample);
  expect(getCachedPreviewBlock(ref)).toEqual(sample);
});

test("parseBlockControls validates declarative preview.push controls and ignores malformed definitions", () => {
  const controls = parseBlockControls({
    controls: [
      {
        action: "apply_params",
        label: "Apply Tuning",
        delivery: "at_boundary",
        fields: [
          { name: "temperature", label: "Temp", kind: "number", min: 0, max: 2, default: 0.7, required: true },
          { name: "mode", kind: "single_select", options: ["fast", "balanced", "deep"], default: "balanced" },
          { name: "tags", kind: "multi_select", options: ["gpu", "linux"] },
          { name: "dry_run", kind: "confirm", default: true },
          { name: "invalid_select", kind: "single_select", options: [] },
          { name: "../bad", kind: "text" },
        ],
      },
      { action: "apply_params", label: "Duplicate Ignored" },
      { action: "BadUppercase", label: "Invalid Slug" },
      { action: "node_click", label: "Select Node" },
    ],
  });
  expect(controls).toHaveLength(2);
  expect(controls[0]?.action).toBe("apply_params");
  expect(controls[0]?.delivery).toBe("at_boundary");
  expect(controls[0]?.fields.map((f) => f.name)).toEqual(["temperature", "mode", "tags", "dry_run"]);
  expect(controls[1]?.action).toBe("node_click");
  expect(controls[1]?.delivery).toBe("next_turn");
});

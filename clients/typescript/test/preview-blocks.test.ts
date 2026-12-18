import { expect, test } from "bun:test";
import type { Dtos } from "../src/index.ts";
import { classifyRuntimeUserMessage } from "../web/delivery.ts";
import { readDiagramPalette } from "../web/diagram-renderer.ts";
import {
  clearPreviewBlockCache,
  decodePreviewImageBlob,
  getCachedPreviewBlock,
  invalidateCachedPreviewBlock,
  mountHtmlPreviewStage,
  parseBlockControls,
  parseBlockWidgets,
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
  invalidateCachedPreviewBlock(ref);
  expect(getCachedPreviewBlock(ref)).toBeUndefined();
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
      { action: "bad action!", label: "Invalid Slug" },
      { action: "config.apply", label: "Apply Config" },
      { action: "node_click", label: "Select Node" },
    ],
  });
  expect(controls).toHaveLength(3);
  expect(controls[0]?.action).toBe("apply_params");
  expect(controls[0]?.delivery).toBe("at_boundary");
  expect(controls[0]?.fields.map((f) => f.name)).toEqual(["temperature", "mode", "tags", "dry_run"]);
  expect(controls[1]?.action).toBe("config.apply");
  expect(controls[2]?.action).toBe("node_click");
  expect(controls[2]?.delivery).toBe("next_turn");
});

test("mountHtmlPreviewStage echoes string reqId on interact_ack for window.atman.send", async () => {
  const originalDocument = globalThis.document;
  const originalLocation = globalThis.location;

  let transferredPort: MessagePort | undefined;
  let loadHandler: (() => void) | undefined;

  const fakeIframe = {
    className: "",
    title: "",
    src: "",
    attrs: new Map<string, string>(),
    setAttribute(name: string, value: string) {
      this.attrs.set(name, value);
    },
    addEventListener(type: string, fn: () => void) {
      if (type === "load") loadHandler = fn;
    },
    contentWindow: {
      postMessage(msg: unknown, _targetOrigin: string, transfer?: MessagePort[]) {
        if (msg === "atman-preview-html") {
          transferredPort = transfer?.[0];
        }
      },
    },
    remove() {},
  };

  const fakeContainer = {
    replaceChildren() {},
  } as unknown as HTMLElement;

  (globalThis as unknown as Record<string, unknown>).document = {
    createElement(tag: string) {
      if (tag === "iframe") return fakeIframe;
      throw new Error(`unexpected tag ${tag}`);
    },
  };
  (globalThis as unknown as Record<string, unknown>).location = {
    href: "http://127.0.0.1:49672/",
  };

  try {
    const received: { action: string; payload: Record<string, unknown> }[] = [];
    const stage = mountHtmlPreviewStage(fakeContainer, {
      fragment: "<button>Ping</button>",
      dark: true,
      palette: readDiagramPalette(true),
      title: "Demo",
      onInteract: async (action, payload) => {
        received.push({ action, payload });
        return { accepted: true, delivery: "next_turn" };
      },
    });

    loadHandler?.();
    expect(transferredPort).toBeDefined();

    const ack = await new Promise<Record<string, unknown>>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("interact_ack timed out")), 1500);
      transferredPort!.onmessage = (ev) => {
        const msg = ev.data as Record<string, unknown>;
        if (msg.type === "interact_ack") {
          clearTimeout(timer);
          resolve(msg);
        }
      };
      transferredPort!.postMessage({ type: "ready" });
      transferredPort!.postMessage({
        type: "interact",
        reqId: "req_1",
        action: "microapp_ping",
        payload: { clicks: 3 },
      });
    });

    expect(received).toEqual([{ action: "microapp_ping", payload: { clicks: 3 } }]);
    expect(ack).toEqual({
      type: "interact_ack",
      reqId: "req_1",
      ok: true,
      result: { accepted: true, delivery: "next_turn" },
    });

    stage.destroy();
    transferredPort!.close();
  } finally {
    (globalThis as unknown as Record<string, unknown>).document = originalDocument;
    (globalThis as unknown as Record<string, unknown>).location = originalLocation;
  }
});

test("parseBlockControls deduplicates options, defaults required=true, and preserves placeholder/multiline", () => {
  const controls = parseBlockControls({
    controls: [
      {
        action: "submit_note",
        label: "Submit Note",
        fields: [
          { name: "env", kind: "single_select", options: ["dev", "dev", "prod"] },
          { name: "note", kind: "text", required: false, multiline: true, placeholder: "Optional context" },
        ],
      },
    ],
  });
  expect(controls).toHaveLength(1);
  expect(controls[0]?.fields[0]?.options).toEqual(["dev", "prod"]);
  expect(controls[0]?.fields[0]?.required).toBe(true);
  expect(controls[0]?.fields[1]?.required).toBe(false);
  expect(controls[0]?.fields[1]?.multiline).toBe(true);
  expect(controls[0]?.fields[1]?.placeholder).toBe("Optional context");

  const ref = { projectId: "p1", topicId: "t1", blockId: "b1" };
  const sample = {
    flow: { session_id: "00000000-0000-0000-0000-000000000001", instance_id: "00000000-0000-0000-0000-000000000002" },
    project_id: "p1",
    project_name: "demo",
    topic_id: "t1",
    topic_title: "Demo",
    block: { id: "b1", created_at: "2026-01-01T00:00:00Z", kind: "markdown", payload: { content: "hi" } },
  };
  setCachedPreviewBlock(ref, sample, "scope-a");
  expect(getCachedPreviewBlock(ref, "scope-a")).toEqual(sample);
  expect(getCachedPreviewBlock(ref, "scope-b")).toBeUndefined();
  clearPreviewBlockCache();
  expect(getCachedPreviewBlock(ref, "scope-a")).toBeUndefined();
});

test("classifyRuntimeUserMessage renders preview_interaction and remote watcher deliveries cleanly", () => {
  const makeItem = (text: string, userTurn = false): Dtos["ConversationItem"] => ({
    id: { commit: 1, fact: 1, item: 0, message: 0 },
    ...(userTurn
      ? {
          user_turn: {
            kind: "before_user_turn" as const,
            input: "0194f2c1-0000-7000-8000-000000000010",
            lease: {
              epoch: 1,
              flow: {
                session_id: "0194f2c1-0000-7000-8000-000000000001",
                instance_id: "0194f2c1-0000-7000-8000-000000000002",
              },
              run: "0194f2c1-0000-7000-8000-000000000008",
              turn: "0194f2c1-0000-7000-8000-000000000009",
            },
            receipt: {
              journal_id: "0194f2c1-0000-7000-8000-000000000011",
              sequence: 1,
              digest: "a".repeat(64),
            },
          },
        }
      : {}),
    body: {
      kind: "message",
      role: "user",
      turn: "0194f2c1-0000-7000-8000-000000000009",
      parts: [{ kind: "text", text }],
    },
  });

  const internalEnvelope =
    "Runtime inbox delivery.\n" +
    JSON.stringify({
      accepted_at: "2026-12-18T00:00:00Z",
      request: {
        payload: {
          kind: "internal",
          data: {
            content: {
              kind: "preview_interaction",
              topic_title: "Physics Lab",
              action: "apply_params",
              payload: { stiffness: 300 },
            },
          },
        },
      },
    });
  const previewCard = classifyRuntimeUserMessage(makeItem(internalEnvelope));
  expect(previewCard.kind).toBe("delivery");
  if (previewCard.kind === "delivery") {
    expect(previewCard.card.kind).toBe("preview");
    expect(previewCard.card.label).toBe("preview · apply_params · Physics Lab");
    expect(previewCard.card.body).toContain("\"stiffness\": 300");
  }

  const watcherEnvelope =
    "Runtime inbox delivery.\n" +
    JSON.stringify({
      accepted_at: "2026-12-18T00:00:00Z",
      request: {
        payload: {
          kind: "watcher",
          data: {
            content: {
              kind: "remote_final_answer",
              host: "gpu-box",
              handle: "gpu-box:11111111/22222222",
              answer: "Training finished at loss 0.04",
            },
          },
        },
      },
    });
  const watcherCard = classifyRuntimeUserMessage(makeItem(watcherEnvelope));
  expect(watcherCard.kind).toBe("delivery");
  if (watcherCard.kind === "delivery") {
    expect(watcherCard.card.kind).toBe("child");
    expect(watcherCard.card.label).toContain("remote reply");
    expect(watcherCard.card.body).toContain("Training finished at loss 0.04");
  }

  const tuiJson = JSON.stringify({
    type: "preview_interaction",
    topic_id: "release",
    action: "approve",
    payload: { confirmed: true },
  });
  const tuiCard = classifyRuntimeUserMessage(makeItem(tuiJson, true));
  expect(tuiCard.kind).toBe("delivery");
  if (tuiCard.kind === "delivery") {
    expect(tuiCard.card.kind).toBe("preview");
    expect(tuiCard.card.label).toBe("preview · approve · release");
  }
});

test("parseBlockWidgets validates kpi, progress, and checklist declarative widgets", () => {
  const widgets = parseBlockWidgets({
    widgets: [
      {
        kind: "kpi",
        title: "Summary",
        items: [
          { label: "Pass", value: "42/42", tone: "success" },
          { label: "Bad", value: "" },
        ],
      },
      { kind: "progress", label: "Deploy", value: 60, max: 100, tone: "accent", note: "canary" },
      { kind: "progress", label: "Invalid", value: -5, max: 100 },
      {
        kind: "checklist",
        items: [
          { label: "Build", status: "done" },
          { label: "Smoke", status: "running", note: "2/3" },
        ],
      },
    ],
  });
  expect(widgets).toHaveLength(3);
  expect(widgets[0]?.kind).toBe("kpi");
  expect(widgets[1]?.kind).toBe("progress");
  expect(widgets[2]?.kind).toBe("checklist");
});

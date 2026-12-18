import { expect, test } from "bun:test";
import { RemoteError, type Dtos } from "../src/index.ts";
import { classifyRuntimeUserMessage } from "../web/delivery.ts";
import { readDiagramPalette } from "../web/diagram-renderer.ts";
import {
  clearPreviewBlockCache,
  decodePreviewImageBlob,
  defaultPreviewFieldValue,
  discreteIntegerScale,
  getCachedPreviewBlock,
  getPreviewInteractiveState,
  interactPreviewWithRefresh,
  invalidateCachedPreviewBlock,
  isStalePreviewTokenError,
  mountHtmlPreviewStage,
  parseBlockControls,
  parseBlockWidgets,
  previewBlockRef,
  previewInteractiveStateKey,
  setCachedPreviewBlock,
  setPreviewInteractiveState,
  smartNumberStep,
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
    expect(previewCard.card.body).toBe("stiffness: 300");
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

test("parseBlockWidgets supports title alias for progress widgets while preferring non-empty label", () => {
  const widgets = parseBlockWidgets({
    widgets: [
      { kind: "progress", title: "  Build Progress  ", value: 40, max: 100 },
      { kind: "progress", label: "   ", title: "Fallback Title", value: 50, max: 100 },
      { kind: "progress", label: "Primary Label", title: "Ignored Title", value: 75, max: 100 },
      { kind: "progress", label: "   ", title: "   ", value: 20, max: 100 },
    ],
  });
  expect(widgets).toEqual([
    { kind: "progress", label: "Build Progress", value: 40, max: 100, tone: "neutral" },
    { kind: "progress", label: "Fallback Title", value: 50, max: 100, tone: "neutral" },
    { kind: "progress", label: "Primary Label", value: 75, max: 100, tone: "neutral" },
  ]);
});

test("smartNumberStep and discreteIntegerScale match TUI inline_widget parity", () => {
  // Continuous small ranges stay 0.1 without discrete pips.
  expect(smartNumberStep(0, 1)).toBe(0.1);
  expect(smartNumberStep(0, 2)).toBe(0.1);
  expect(discreteIntegerScale(0, 1)).toBeUndefined();
  expect(discreteIntegerScale(0, 2)).toBeUndefined();

  // Small non-negative whole-integer scales (2..=10 values) step by 1 and produce discrete pips.
  expect(smartNumberStep(1, 5)).toBe(1);
  expect(smartNumberStep(0, 10)).toBe(1);
  expect(discreteIntegerScale(1, 5)).toEqual({ lo: 1, count: 5 });
  expect(discreteIntegerScale(1, 10)).toEqual({ lo: 1, count: 10 });
  expect(discreteIntegerScale(0, 9)).toEqual({ lo: 0, count: 10 });
  expect(discreteIntegerScale(5, 10)).toEqual({ lo: 5, count: 6 });

  // 0..=10 has 11 values (> 10), so it stays a step=1 continuous integer range.
  expect(discreteIntegerScale(0, 10)).toBeUndefined();

  // Fractional bounds, negative lower bounds, wide ranges, and unbounded ranges never produce discrete pips.
  expect(smartNumberStep(0.5, 5.5)).toBe(0.5);
  expect(discreteIntegerScale(0.5, 5.5)).toBeUndefined();
  expect(smartNumberStep(-3, 3)).toBe(1);
  expect(discreteIntegerScale(-3, 3)).toBeUndefined();
  expect(smartNumberStep(0, 100)).toBe(1);
  expect(smartNumberStep(0, 1000)).toBe(10);
  expect(discreteIntegerScale(0, 100)).toBeUndefined();
  expect(smartNumberStep(undefined, 5)).toBe(1);
  expect(discreteIntegerScale(undefined, 5)).toBeUndefined();
});

test("defaultPreviewFieldValue validates defaultValue against field options, kind, and bounds", () => {
  expect(defaultPreviewFieldValue({
    name: "env", kind: "single_select", options: ["dev", "prod"], defaultValue: "staging", required: true,
  })).toBe("dev");
  expect(defaultPreviewFieldValue({
    name: "env", kind: "single_select", options: ["dev", "prod"], defaultValue: "staging", required: false,
  })).toBe("");
  expect(defaultPreviewFieldValue({
    name: "env", kind: "single_select", options: ["dev", "prod"], defaultValue: "prod", required: true,
  })).toBe("prod");
  expect(defaultPreviewFieldValue({
    name: "tags", kind: "multi_select", options: ["a", "b", "c"], defaultValue: ["b", "invalid", "a", "b", "c"], max: 2, required: true,
  })).toEqual(["b", "a"]);
  expect(defaultPreviewFieldValue({
    name: "rating", kind: "number", options: [], min: 1, max: 5, defaultValue: 9, required: true,
  })).toBe(5);
  expect(defaultPreviewFieldValue({
    name: "opt_num", kind: "number", options: [], min: 0, max: 100, required: false,
  })).toBeUndefined();
  expect(defaultPreviewFieldValue({
    name: "flag", kind: "confirm", options: [], defaultValue: "yes" as unknown as boolean, required: true,
  })).toBe(false);
});

test("delivery formatting uses key: value lines, omits internal metadata, trims whitespace topic_title, and strips !nudge prefix", () => {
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

  const envelopeWithMetadata =
    "Runtime inbox delivery.\n" +
    JSON.stringify({
      accepted_at: "2026-12-18T00:00:00Z",
      request: {
        payload: {
          kind: "internal",
          data: {
            content: {
              kind: "preview_interaction",
              topic_title: "   ",
              title: "Release Controls",
              topic_id: "release",
              action: "deploy",
              payload: {
                request_id: "0194f2c1-0000-7000-8000-000000000099",
                project_id: "p1",
                block_id: "b1",
                env: "prod",
                tags: ["canary", "arm64"],
                rating: 5,
              },
            },
          },
        },
      },
    });
  const card = classifyRuntimeUserMessage(makeItem(envelopeWithMetadata));
  expect(card.kind).toBe("delivery");
  if (card.kind === "delivery") {
    expect(card.card.kind).toBe("preview");
    expect(card.card.label).toBe("preview · deploy · Release Controls");
    expect(card.card.body).toBe("env: prod\ntags: canary, arm64\nrating: 5");
  }

  const nudgedLegacy =
    "!nudge " +
    JSON.stringify({
      type: "preview_interaction",
      topic_title: "   ",
      topic_id: "release",
      action: "ship",
      payload: { request_id: "omit-me", canary: true },
    });
  const nudgedCard = classifyRuntimeUserMessage(makeItem(nudgedLegacy, true));
  expect(nudgedCard.kind).toBe("delivery");
  if (nudgedCard.kind === "delivery") {
    expect(nudgedCard.card.kind).toBe("preview");
    expect(nudgedCard.card.label).toBe("preview · ship · release");
    expect(nudgedCard.card.body).toBe("canary: true");
  }
});

test("interactPreviewWithRefresh reuses the exact same requestId across stale-token refresh retries", async () => {
  const seenRequestIds: (string | undefined)[] = [];
  const seenTokens: string[] = [];
  let attempts = 0;

  const target = { projectId: "proj-1", topicId: "topic-1", blockId: "blk-1" };
  const refreshedBlock: Dtos["FlowPreviewBlockResponse"] = {
    flow: { session_id: "00000000-0000-0000-0000-000000000001", instance_id: "00000000-0000-0000-0000-000000000002" },
    project_id: "proj-1",
    project_name: "demo",
    topic_id: "topic-1",
    topic_title: "Demo",
    interaction_token: "fresh-token-2",
    block: { id: "blk-1", created_at: "2026-01-01T00:00:00Z", kind: "markdown", payload: { content: "" } },
  };

  const result = await interactPreviewWithRefresh({
    target,
    scope: "scope-test",
    interactionToken: "stale-token-1",
    action: "approve",
    payload: { confirmed: true },
    interact: async (req) => {
      attempts += 1;
      seenRequestIds.push(req.requestId);
      seenTokens.push(req.interactionToken);
      if (attempts === 1) {
        throw new RemoteError(-32000, "Preview capability token expired; reload the preview block", null);
      }
      return {
        flow: refreshedBlock.flow,
        request_id: req.requestId ?? "missing",
        message_id: "0194f2c1-0000-7000-8000-000000000055",
        accepted: true,
        delivery: "at_boundary",
      };
    },
    read: async () => refreshedBlock,
  });

  expect(attempts).toBe(2);
  expect(seenTokens).toEqual(["stale-token-1", "fresh-token-2"]);
  expect(seenRequestIds[0]).toBeTruthy();
  expect(seenRequestIds[0]).toBe(seenRequestIds[1]);
  expect(result.request_id).toBe(seenRequestIds[0]!);

  // Validation errors mentioning "token" or bare "expired", and non-RemoteError errors,
  // must NOT trigger a preview block refresh or retry.
  expect(isStalePreviewTokenError(new RemoteError(-32602, "invalid interaction_token", null))).toBe(true);
  expect(isStalePreviewTokenError(new RemoteError(-32602, "Field 'token' is required", null))).toBe(false);
  expect(isStalePreviewTokenError(new RemoteError(-32602, "Offer expired before submission", null))).toBe(false);
  expect(isStalePreviewTokenError(new Error("Preview capability token expired"))).toBe(false);

  for (const rejected of [
    new RemoteError(-32602, "Field 'token' is required", null),
    new RemoteError(-32602, "Offer expired before submission", null),
    new Error("Preview capability token expired"),
  ]) {
    let readCalls = 0;
    let interactCalls = 0;
    await expect(
      interactPreviewWithRefresh({
        target,
        scope: "scope-test",
        interactionToken: "tok-valid",
        action: "approve",
        payload: { confirmed: true },
        interact: async () => {
          interactCalls += 1;
          throw rejected;
        },
        read: async () => {
          readCalls += 1;
          return refreshedBlock;
        },
      }),
    ).rejects.toThrow(rejected.message);
    expect(interactCalls).toBe(1);
    expect(readCalls).toBe(0);
  }

  // Interactive card state cache preserves edits across collapse/expand, isolates scopes, and clears on reset.
  const stateKeyA = previewInteractiveStateKey(target, "session-a");
  const stateKeyB = previewInteractiveStateKey(target, "session-b");
  expect(stateKeyA).not.toBe(stateKeyB);
  setPreviewInteractiveState(stateKeyA, {
    selectedFormIdx: 1,
    fieldValues: { "blk-1:tune:rating": 4 },
    numberDrafts: { "blk-1:tune:rating": "4" },
    controlStatuses: { approve: { state: "sent", delivery: "at_boundary" } },
    lastSubmittedAt: { approve: 12345 },
  });
  expect(getPreviewInteractiveState(stateKeyA)?.fieldValues["blk-1:tune:rating"]).toBe(4);
  expect(getPreviewInteractiveState(stateKeyB)).toBeUndefined();
  clearPreviewBlockCache();
  expect(getPreviewInteractiveState(stateKeyA)).toBeUndefined();
});

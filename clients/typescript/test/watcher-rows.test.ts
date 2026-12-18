import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { Dtos } from "../src/index.ts";
import { classifyRuntimeUserMessage } from "../web/delivery.ts";
import {
  canCancelWatcher,
  canEditWatcher,
  formatCooldownMs,
  formatFires,
  watcherKindBadge,
  watcherPattern,
  watcherSummaryTitle,
} from "../web/watcher-rows.ts";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

function makeUserItem(text: string): Dtos["ConversationItem"] {
  return {
    id: { commit: 1, fact: 1, item: 0, message: 0 },
    body: {
      kind: "message",
      role: "user",
      turn: "0194f2c1-0000-7000-8000-000000000009",
      parts: [{ kind: "text", text }],
    },
  };
}

function makeWatcherEnvelope(content: Record<string, unknown>): string {
  return (
    "Runtime inbox delivery.\n" +
    JSON.stringify({
      accepted_at: "2026-12-18T12:00:00Z",
      request: {
        payload: {
          kind: "watcher",
          data: { content },
        },
      },
    })
  );
}

test("classifyRuntimeUserMessage formats remote_watch_matched, expired, source_closed and waiting without raw JSON", () => {
  const matched = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_watch_matched",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222/term/33333333",
        source_kind: "terminal",
        pattern: "PANIC|OOM",
        merged_count: 4,
        matches: ["PANIC: CUDA OOM on device 0\x1b[31m", "fatal: worker exited"],
        exit_code: 42,
        gap_detected: true,
        fire_sequence: 3,
      }),
    ),
  );
  expect(matched.kind).toBe("delivery");
  if (matched.kind === "delivery") {
    expect(matched.card.kind).toBe("watcher");
    expect(matched.card.label).toContain("watch match");
    expect(matched.card.label).toContain("@gpu-box");
    expect(matched.card.label).toContain("terminal");
    expect(matched.card.label).toContain("×4 coalesced");
    expect(matched.card.label).toContain("exit 42");
    expect(matched.card.label).toContain("gap detected");
    expect(matched.card.label).not.toContain("remote watch matched");
    expect(matched.card.body).toContain("PANIC: CUDA OOM on device 0");
    expect(matched.card.body).toContain("fatal: worker exited");
    expect(matched.card.body).toContain("@gpu-box:11111111/22222222/term/33333333");
    expect(matched.card.body).toContain("gap detected");
    expect(matched.card.body).not.toContain('"fire_sequence"');
    expect(matched.card.body).not.toContain("{\n");
    expect(matched.card.body).not.toContain("\x1b[31m");
  }

  const singleFlow = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_watch_matched",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222",
        source_kind: "flow",
        pattern: null,
        merged_count: 1,
        matches: ["Deployment complete."],
        exit_code: null,
        gap_detected: false,
        fire_sequence: 1,
      }),
    ),
  );
  expect(singleFlow.kind).toBe("delivery");
  if (singleFlow.kind === "delivery") {
    expect(singleFlow.card.label).toContain("@gpu-box");
    expect(singleFlow.card.label).toContain("flow");
    expect(singleFlow.card.label).not.toContain("coalesced");
    expect(singleFlow.card.label).not.toContain("gap detected");
    expect(singleFlow.card.body).toContain("Deployment complete.");
  }

  const expired = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_watch_expired",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222/term/33333333",
        pattern: "READY",
      }),
    ),
  );
  expect(expired.kind).toBe("delivery");
  if (expired.kind === "delivery") {
    expect(expired.card.label).toContain("watch expired");
    expect(expired.card.label).toContain("@gpu-box");
    expect(expired.card.body).toContain("No match for READY before the deadline.");
    expect(expired.card.body).not.toContain("{\n");
  }

  const closed = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_watch_source_closed",
        event: "remote_watch_source_closed",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222/term/33333333",
        target: "gpu-box:11111111/22222222/term/33333333",
        source_kind: "terminal",
        pattern: "PANIC",
        reason: "Terminal owner is unavailable",
      }),
    ),
  );
  expect(closed.kind).toBe("delivery");
  if (closed.kind === "delivery") {
    expect(closed.card.label).toContain("watch closed");
    expect(closed.card.label).toContain("@gpu-box");
    expect(closed.card.label).toContain("terminal");
    expect(closed.card.body).toContain("Terminal owner is unavailable");
    expect(closed.card.body).toContain("pattern: PANIC");
    expect(closed.card.body).not.toContain('"source_kind"');
    expect(closed.card.body).not.toContain("{\n");
  }

  const waiting = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_interaction_waiting",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222",
        approvals: [
          { id: "0194f2c1-0000-7000-8000-000000000011", tool: "bash.spawn" },
          { id: "0194f2c1-0000-7000-8000-000000000012", tool: "fs.write" },
        ],
        waiting_forms: [
          { id: "0194f2c1-0000-7000-8000-000000000013", title: "Confirm deploy" },
        ],
        compact_review: null,
        hint: "Watched remote flow is paused waiting for operator approval or form input on that Host.",
      }),
    ),
  );
  expect(waiting.kind).toBe("delivery");
  if (waiting.kind === "delivery") {
    expect(waiting.card.label).toContain("remote waiting");
    expect(waiting.card.label).toContain("@gpu-box");
    expect(waiting.card.body).toContain("2 approvals · 1 form");
  }

  const waitingNumericFallback = classifyRuntimeUserMessage(
    makeUserItem(
      makeWatcherEnvelope({
        kind: "remote_interaction_waiting",
        host: "gpu-box",
        handle: "gpu-box:11111111/22222222",
        approvals: 1,
        waiting_forms: 2,
        compact_review: { id: "0194f2c1-0000-7000-8000-000000000014", slice_count: 3 },
        hint: "Waiting.",
      }),
    ),
  );
  expect(waitingNumericFallback.kind).toBe("delivery");
  if (waitingNumericFallback.kind === "delivery") {
    expect(waitingNumericFallback.card.body).toContain("1 approval · 2 forms · compact review");
  }
});

test("watcher-rows renders remote_mesh watchers cleanly and blocks Edit while keeping Cancel", () => {
  const filterLabel = (f: Dtos["WatchEventRule"]) => f.kind;
  const meshFlowRow: Dtos["WatcherRow"] = {
    definition: {
      id: "0194f2c1-0000-7000-8000-000000000099",
      once: false,
      expires_at: null,
      source: {
        kind: "process",
        source: {
          kind: "bash",
          handle: "gpu-box:1111/2222",
          incarnation: "0194f2c1-0000-7000-8000-000000000002",
        },
        pattern: "final_answer",
      },
    },
    status: "active",
    registered_at: "2026-12-18T10:00:00Z",
    matched: 3,
    pending: 1,
    input_committed: 2,
    cancelled: 0,
    last_event: "matched (2026-12-18T10:05:00Z)",
    remote_mesh: {
      host: "gpu-box",
      target_kind: "flow",
      target: "@gpu-box:1111/2222",
      event: "final_answer",
      cooldown_ms: 10_000,
      max_fires: 5,
      fires_count: 2,
      last_matched_at: "2026-12-18T10:05:00Z",
      last_error: null,
    },
  };

  const meshTermRow: Dtos["WatcherRow"] = {
    ...meshFlowRow,
    definition: {
      ...meshFlowRow.definition,
      id: "0194f2c1-0000-7000-8000-000000000100",
      source: {
        kind: "process",
        source: {
          kind: "terminal",
          handle: "gpu-box:1111/2222/term/3333",
          incarnation: "0194f2c1-0000-7000-8000-000000000003",
        },
        pattern: "PANIC",
      },
    },
    remote_mesh: {
      host: "gpu-box",
      target_kind: "terminal",
      target: "@gpu-box:1111/2222/term/3333",
      event: null,
      cooldown_ms: 75_000,
      max_fires: null,
      fires_count: 1,
      last_matched_at: null,
      last_error: "transient disconnect",
    },
  };

  const localBashRow: Dtos["WatcherRow"] = {
    definition: {
      id: "0194f2c1-0000-7000-8000-000000000101",
      once: true,
      expires_at: null,
      source: {
        kind: "process",
        source: {
          kind: "bash",
          handle: "b3",
          incarnation: "0194f2c1-0000-7000-8000-000000000004",
        },
        pattern: "DONE",
      },
    },
    status: "active",
    registered_at: "2026-12-18T10:00:00Z",
    matched: 0,
    pending: 0,
    input_committed: 0,
    cancelled: 0,
    last_event: null,
    remote_mesh: null,
  };

  expect(watcherKindBadge(meshFlowRow)).toBe("Remote flow");
  expect(watcherKindBadge(meshFlowRow)).not.toBe("Bash");
  expect(watcherSummaryTitle(meshFlowRow, filterLabel)).toBe("@gpu-box:1111/2222");
  expect(watcherPattern(meshFlowRow)).toBeUndefined();
  expect(formatCooldownMs(10_000)).toBe("10s");
  expect(formatFires(meshFlowRow.remote_mesh!)).toBe("2 / 5");
  expect(canEditWatcher(meshFlowRow, true)).toBe(false);
  expect(canCancelWatcher(meshFlowRow, true)).toBe(true);

  expect(watcherKindBadge(meshTermRow)).toBe("Remote terminal");
  expect(watcherSummaryTitle(meshTermRow, filterLabel)).toBe("@gpu-box:1111/2222/term/3333");
  expect(watcherPattern(meshTermRow)).toBe("PANIC");
  expect(formatCooldownMs(75_000)).toBe("1m 15s");
  expect(formatFires(meshTermRow.remote_mesh!)).toBe("1");
  expect(canEditWatcher(meshTermRow, true)).toBe(false);
  expect(canCancelWatcher(meshTermRow, true)).toBe(true);

  expect(watcherKindBadge(localBashRow)).toBe("Bash");
  expect(watcherSummaryTitle(localBashRow, filterLabel)).toBe("b3");
  expect(canEditWatcher(localBashRow, true)).toBe(true);
  expect(canCancelWatcher(localBashRow, true)).toBe(true);

  const svelte = read("WatcherDirectory.svelte");
  expect(svelte).toContain("canEditWatcher(row, saveSupported) && !row.remote_mesh");
  expect(svelte).toContain("canCancelWatcher(row, cancelSupported)");
  expect(svelte).toContain("mesh.last_error");
  expect(svelte).toContain("mesh.last_matched_at");
});

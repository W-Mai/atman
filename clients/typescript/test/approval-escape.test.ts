import { expect, test } from "bun:test";
import { ApprovalActivity, type ApprovalView } from "../web/approval-activity.ts";
import { allowLabel, auditRows, escapeAll, nextDenial } from "../web/approval-review.ts";
import { HIDDEN } from "../web/tool-safe.ts";
import type { ApprovalSnapshot } from "../src/approvals.ts";

const request = (id: string) => ({ id, revision: 1, requestingRun: "run", tool: "bash.spawn", tier: "T1", sameToolGrant: false,
  review: { intent: `intent ${id}`, risks: [], targets: [], incomplete: false } });
const snap = (groups: { id: string; members: string[] }[], requests: string[]) =>
  ({ state: "ready", groups: groups.map(group => ({ ...group, revision: 1, label: group.id })), requests: requests.map(request) }) as unknown as ApprovalSnapshot;

test("the next denial is a group first, then a request that is in no group, then nothing", () => {
  expect(nextDenial(snap([{ id: "g1", members: ["r1", "r2"] }], ["r1", "r2", "r3"]))).toEqual({ kind: "group", id: "g1" });
  expect(nextDenial(snap([], ["r3", "r4"]))).toEqual({ kind: "requests", ids: ["r3"] });
  expect(nextDenial(snap([], []))).toBeUndefined();
  expect(nextDenial(undefined)).toBeUndefined();
  expect(nextDenial({ ...snap([], ["r1"]), state: "capacity" })).toBeUndefined();
});

test("Esc stops the turn only after every denial went through", async () => {
  const order: string[] = [];
  const steps = (denied: boolean, stops: boolean) => ({
    denyAll: async () => { order.push("deny"); return denied; },
    stopTurn: () => { order.push("stop"); return stops; },
  });
  expect(await escapeAll(steps(true, true))).toBe("stopped");
  expect(order).toEqual(["deny", "stop"]);
  order.length = 0;
  expect(await escapeAll(steps(false, true))).toBe("unfinished");
  expect(order).toEqual(["deny"]);
  expect(await escapeAll(steps(true, false))).toBe("denied");
});

const address = { session_id: "s", instance_id: "i" };
function harness(options: { remove?: boolean; fail?: string; capacity?: boolean; receipts?: boolean } = {}) {
  const calls: string[] = [];
  let queue = { groups: [{ id: "g1", members: ["r1", "r2"] }], requests: ["r1", "r2", "r3"] };
  const approvals = {
    observe: async () => ({ ...snap(queue.groups, queue.requests), flow: address, decisionReceipts: true,
      ...(options.capacity && calls.length > 0 ? { state: "capacity" } : {}) }),
    resolve: async (_snapshot: unknown, selection: { kind: string; id?: string; ids?: string[] }, action: string) => {
      const id = selection.kind === "group" ? selection.id! : selection.ids![0]!;
      calls.push(`${action}:${id}`);
      if (id === options.fail) throw new Error("boom");
      if (options.remove !== false) {
        queue = selection.kind === "group"
          ? { groups: [], requests: queue.requests.filter(r => !queue.groups[0]!.members.includes(r)) }
          : { groups: queue.groups, requests: queue.requests.filter(r => r !== id) };
      }
      return { action, flow: address, requestIds: [id], state: "acknowledged", decisions: [] };
    },
  };
  const views: (ApprovalView | undefined)[] = [];
  const activity = new ApprovalActivity(view => views.push(view));
  activity.connect(options.receipts ? { get: () => undefined, add: () => true, remove: () => undefined } as never : true);
  activity.select({ flow: { address, approvals } as never, label: "flow" });
  return { activity, calls, views, latest: () => views.at(-1)! };
}
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(resolve => setTimeout(resolve, 0)); };

test("deny all sends one denial per group and per ungrouped request, each against a fresh queue", async () => {
  const { activity, calls, latest } = harness();
  await settle();
  expect(activity.review(latest(), { kind: "requests", ids: ["r3"] })).toBe(true);
  expect(latest().canDecide).toBe(true);
  expect(await activity.denyAll(latest())).toBe(true);
  expect(calls).toEqual(["deny:g1", "deny:r3"]);
  await settle();
  expect(latest().notice?.state).toBe("settled");
  expect(latest().sending).toBe(false);
});

test("deny all stops at a failed denial and at a queue that does not drain, and never reports success", async () => {
  const failing = harness({ fail: "g1" });
  await settle();
  failing.activity.review(failing.latest(), { kind: "requests", ids: ["r3"] });
  expect(await failing.activity.denyAll(failing.latest())).toBe(false);
  expect(failing.calls).toEqual(["deny:g1"]);
  await settle();
  expect(failing.latest().notice?.state).toBe("unknown");
  const stuck = harness({ remove: false });
  await settle();
  stuck.activity.review(stuck.latest(), { kind: "requests", ids: ["r3"] });
  expect(await stuck.activity.denyAll(stuck.latest())).toBe(false);
  expect(stuck.calls).toEqual(["deny:g1"]);
});

test("a queue that stops being readable midway is not an empty queue", async () => {
  const { activity, calls, latest } = harness({ capacity: true });
  await settle();
  activity.review(latest(), { kind: "requests", ids: ["r3"] });
  expect(await activity.denyAll(latest())).toBe(false);
  expect(calls).toEqual(["deny:g1"]);
});

test("a view that is out of date, or a paired device's scoped grant, cannot deny the whole queue", async () => {
  const { activity, calls, views, latest } = harness();
  await settle();
  activity.review(latest(), { kind: "requests", ids: ["r3"] });
  const old = views.at(-2)!;
  expect(await activity.denyAll(old)).toBe(false);
  // The scoped path has a live, decidable view too: only the grant keeps it from deciding the queue.
  const scoped = harness({ receipts: true });
  await settle();
  scoped.activity.review(scoped.latest(), { kind: "requests", ids: ["r3"] });
  expect(scoped.latest().canDecide).toBe(true);
  expect(await scoped.activity.denyAll(scoped.latest())).toBe(false);
  expect([...calls, ...scoped.calls]).toEqual([]);
});

test("the audit shows what the owner sent, as text, and skips what is missing or foreign", () => {
  const rows = auditRows({
    tier: "T2", policy: { snapshot_id: "blake3:" + "a".repeat(64), rule_id: "mode=Steady;tier=T2" },
    provenance: { path: "/w/a.txt", path_origin: "tool_input", workspace_root: "/w", network: true },
    escalation_path: [{ target: { kind: "user" }, action: null, actor: null, at: "2026-01-01T00:00:00Z" }],
    requesting_run_id: "0123456789abcdef", group_ids: ["g"],
  });
  expect(Object.fromEntries(rows)).toMatchObject({ tier: "T2", rule: "mode=Steady;tier=T2", path: "/w/a.txt (tool_input)", workspace: "/w", network: "yes", run: "01234567", groups: "1" });
  expect(rows.find(([label]) => label === "policy")![1]).toHaveLength(24);
  expect(rows.find(([label]) => label === "escalation")![1]).toBe("user · 2026-01-01T00:00:00Z");
  expect(auditRows(undefined)).toEqual([]);
  expect(auditRows({})).toEqual([]);
  expect(auditRows({ tier: 7, policy: "x", provenance: [1], escalation_path: "no" } as never)).toEqual([]);
});

test("audit text is cleaned and masked again on this side, and long text is cut", () => {
  const hostile = "go \u001b[31mred\u001b[0m https://u:hunter2@h.example/x?token=abc123 " + "x".repeat(600);
  const rows = auditRows({ tier: "T1", policy: { rule_id: hostile }, provenance: { path: "/w/\u202egnp.exe" } });
  const text = rows.map(([, value]) => value).join("\n");
  for (const secret of ["hunter2", "abc123", "\u001b", "\u202e"]) expect(text).not.toContain(secret);
  expect(text).toContain(HIDDEN);
  expect(rows.find(([label]) => label === "rule")![1].length).toBeLessThanOrEqual(401);
});

test("a group is allowed as a whole, with its size, by the same call as before", () => {
  const group = { selection: { kind: "group", id: "g" }, requests: [1, 2, 3] } as never;
  const single = { selection: { kind: "requests", ids: ["r"] }, requests: [1] } as never;
  expect(allowLabel(group, "allow_once")).toBe("Allow all 3");
  expect(allowLabel(single, "allow_once")).toBe("Allow once");
  expect(allowLabel(undefined, "allow_once")).toBe("Allow once");
  expect(allowLabel(single, "allow_tool")).toBe("Allow same tool");
  expect(allowLabel(single, "allow_path")).toBe("Allow same path");
});

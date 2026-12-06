import { expect, test } from "bun:test";
import { ApprovalActivity, type ApprovalView } from "../web/approval-activity.ts";
import { allowLabel, auditRows, decisionFeedback, escapeMessage, nextDenial } from "../web/approval-review.ts";
import { HIDDEN } from "../web/tool-safe.ts";
import type { ApprovalSnapshot } from "../src/approvals.ts";

const request = (id: string) => ({ id, revision: 1, requestingRun: "run", tool: "bash.spawn", tier: "T1", sameToolGrant: false,
  review: { intent: `intent ${id}`, risks: [], targets: [], incomplete: false } });
const snap = (groups: { id: string; members: string[] }[], requests: string[]) =>
  ({ state: "ready", groups: groups.map(group => ({ ...group, revision: 1, label: group.id })), requests: requests.map(request) }) as unknown as ApprovalSnapshot;
const set = (...ids: string[]) => new Set(ids);

test("the next denial is a queued group first, then a queued request that is in no group, then nothing", () => {
  const all = set("r1", "r2", "r3", "r4");
  expect(nextDenial(snap([{ id: "g1", members: ["r1", "r2"] }], ["r1", "r2", "r3"]), all, set())).toEqual({ kind: "group", id: "g1" });
  expect(nextDenial(snap([], ["r3", "r4"]), all, set())).toEqual({ kind: "requests", ids: ["r3"] });
  expect(nextDenial(snap([], []), all, set())).toBeUndefined();
  expect(nextDenial(undefined, all, set())).toBeUndefined();
  expect(nextDenial({ ...snap([], ["r1"]), state: "capacity" }, all, set())).toBeUndefined();
  // What was tried is not offered again; a request or group that was not queued at Esc is never offered.
  expect(nextDenial(snap([], ["r3", "r4"]), all, set(JSON.stringify({ kind: "requests", ids: ["r3"] })))).toEqual({ kind: "requests", ids: ["r4"] });
  expect(nextDenial(snap([], ["r3", "r9"]), set("r3"), set(JSON.stringify({ kind: "requests", ids: ["r3"] })))).toBeUndefined();
  expect(nextDenial(snap([{ id: "g1", members: ["r1", "r9"] }], ["r1", "r9"]), set("r1"), set())).toBeUndefined();
});

test("the line after Esc says how many were denied, how many are left, what failed, and whether the stop went out", () => {
  const base = { denied: 3, left: 0, unread: false, failed: false, stopped: true };
  expect(escapeMessage(base)).toBe("3 requests denied. Stop requested.");
  expect(escapeMessage({ ...base, denied: 1 })).toBe("1 request denied. Stop requested.");
  expect(escapeMessage({ ...base, denied: 0, left: 2, failed: true })).toBe("0 requests denied, 2 left pending, a decision failed. Stop requested.");
  expect(escapeMessage({ ...base, left: 1, unread: true, stopped: false })).toBe("3 requests denied, 1 left pending, queue unreadable. Turn not stopped: not available here.");
  expect(decisionFeedback({ sending: false, checking: false, pending: false, notice: { state: "escaped", message: "m" } } as never)).toBe("m");
});

const address = { session_id: "s", instance_id: "i" };
type World = { queue: { groups: { id: string; members: string[] }[]; requests: string[] }; unreadable: boolean };
function harness(options: { remove?: boolean; fail?: string; capacityAfterFirstDenial?: boolean; arrive?: string; receipts?: boolean } = {}) {
  const calls: string[] = [];
  const world: World = { queue: { groups: [{ id: "g1", members: ["r1", "r2"] }], requests: ["r1", "r2", "r3"] }, unreadable: false };
  const approvals = {
    observe: async () => ({ ...snap(world.queue.groups, world.queue.requests), flow: address, decisionReceipts: true,
      ...(world.unreadable || (options.capacityAfterFirstDenial && calls.length > 0) ? { state: "capacity" } : {}) }),
    resolve: async (_snapshot: unknown, selection: { kind: string; id?: string; ids?: string[] }, action: string) => {
      const { queue } = world;
      const id = selection.kind === "group" ? selection.id! : selection.ids![0]!;
      calls.push(`${action}:${id}`);
      if (id === options.fail) throw new Error("boom");
      if (options.remove !== false) {
        world.queue = selection.kind === "group"
          ? { groups: [], requests: queue.requests.filter(r => !queue.groups[0]!.members.includes(r)) }
          : { groups: queue.groups, requests: queue.requests.filter(r => r !== id) };
      }
      // A request that arrives while Esc is being handled.
      if (options.arrive) world.queue = { ...world.queue, requests: [...world.queue.requests, options.arrive] };
      return { action, flow: address, requestIds: [id], state: "acknowledged", decisions: [] };
    },
  };
  const views: (ApprovalView | undefined)[] = [];
  const activity = new ApprovalActivity(view => views.push(view));
  activity.connect(options.receipts ? { get: () => undefined, add: () => true, remove: () => undefined } as never : true);
  activity.select({ flow: { address, approvals } as never, label: "flow" });
  const stops: number[] = [];
  const stop = (result = true) => () => { stops.push(calls.length); return result; };
  return { activity, calls, views, world, stops, stop, latest: () => views.at(-1)! };
}
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(resolve => setTimeout(resolve, 0)); };
async function reviewed(options: Parameters<typeof harness>[0] = {}) {
  const h = harness(options);
  await settle();
  h.activity.review(h.latest(), { kind: "requests", ids: ["r3"] });
  return h;
}
const noticeOf = (h: { latest: () => ApprovalView }) => { const notice = h.latest().notice; return notice?.state === "escaped" ? notice.message : notice?.state; };

test("deny all sends one denial per queued group and request against a fresh queue, then stops the turn", async () => {
  const h = await reviewed();
  expect(h.latest().canDecide).toBe(true);
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual(["deny:g1", "deny:r3"]);
  expect(outcome).toEqual({ denied: 3, left: 0, unread: false, failed: false, stopped: true });
  expect(h.stops).toEqual([2]); // asked once, after both denials
  await settle();
  expect(noticeOf(h)).toBe("3 requests denied. Stop requested.");
  expect(h.latest().sending).toBe(false);
});

test("a failed denial is reported and the stop still goes out", async () => {
  const h = await reviewed({ fail: "g1" });
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual(["deny:g1"]);
  expect(outcome).toEqual({ denied: 0, left: 3, unread: false, failed: true, stopped: true });
  expect(h.stops).toEqual([1]);
  await settle();
  expect(noticeOf(h)).toBe("0 requests denied, 3 left pending, a decision failed. Stop requested.");
});

test("what the owner keeps is tried once and reported as left, not looped on", async () => {
  const h = await reviewed({ remove: false });
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual(["deny:g1", "deny:r3"]);
  expect(outcome).toMatchObject({ denied: 0, left: 3, stopped: true });
});

test("a queue that stops being readable midway is reported, and the stop still goes out", async () => {
  const h = await reviewed({ capacityAfterFirstDenial: true });
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual(["deny:g1"]);
  expect(outcome).toMatchObject({ unread: true, stopped: true });
  expect(outcome!.left).toBeGreaterThan(0);
  await settle();
  expect(noticeOf(h)).toContain("queue unreadable");
});

test("a queue that cannot be read at all is not an empty queue: nothing is denied and the turn is stopped", async () => {
  const h = await reviewed();
  h.world.unreadable = true;
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual([]);
  expect(outcome).toEqual({ denied: 0, left: 3, unread: true, failed: false, stopped: true });
  await settle();
  expect(noticeOf(h)).toBe("0 requests denied, 3 left pending, queue unreadable. Stop requested.");
});

test("a request that arrives after Esc is not denied and not counted", async () => {
  const h = await reviewed({ arrive: "r9" });
  const outcome = await h.activity.denyAll(h.latest(), h.stop());
  expect(h.calls).toEqual(["deny:g1", "deny:r3"]);
  expect(outcome).toEqual({ denied: 3, left: 0, unread: false, failed: false, stopped: true });
  expect(h.world.queue.requests).toContain("r9");
});

test("when the turn cannot be stopped here the notice says so", async () => {
  const h = await reviewed();
  const outcome = await h.activity.denyAll(h.latest(), h.stop(false));
  expect(outcome).toMatchObject({ denied: 3, stopped: false });
  await settle();
  expect(noticeOf(h)).toBe("3 requests denied. Turn not stopped: not available here.");
});

test("a view that is out of date, or a paired device's scoped grant, cannot deny the whole queue or stop the turn", async () => {
  const { activity, calls, views, latest, stops, stop } = harness();
  await settle();
  activity.review(latest(), { kind: "requests", ids: ["r3"] });
  const old = views.at(-2)!;
  expect(await activity.denyAll(old, stop())).toBeUndefined();
  // The scoped path has a live, decidable view too: only the grant keeps it from deciding the queue.
  const scoped = harness({ receipts: true });
  await settle();
  scoped.activity.review(scoped.latest(), { kind: "requests", ids: ["r3"] });
  expect(scoped.latest().canDecide).toBe(true);
  expect(await scoped.activity.denyAll(scoped.latest(), scoped.stop())).toBeUndefined();
  expect([...calls, ...scoped.calls]).toEqual([]);
  expect([...stops, ...scoped.stops]).toEqual([]);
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

test("a pending request opens its review by itself; Hide keeps the queue closed until a new request arrives", async () => {
  const h = harness();
  await settle();
  expect(h.latest().review?.selection).toEqual({ kind: "group", id: "g1" });
  expect(h.latest().canDecide).toBe(true);
  h.activity.dismiss(h.latest());
  expect(h.latest().review).toBeUndefined();
  h.activity.refresh();
  await settle();
  expect(h.latest().review).toBeUndefined();
  h.world.queue = { ...h.world.queue, requests: [...h.world.queue.requests, "r9"] };
  h.activity.refresh();
  await settle();
  expect(h.latest().review?.selection).toEqual({ kind: "requests", ids: ["r9"] });
});

import type { ApprovalAction, ApprovalSelection, ApprovalSnapshot, PendingApproval } from "../src/approvals.ts";
import type { ApprovalView } from "./approval-activity.ts";
import { safeText } from "./tool-safe.ts";

/** Direct keys of the approval review: a allow, d deny, n next queued request, Esc cancel the request. */
export type ReviewKey = "allow" | "deny" | "next" | "cancel";

type KeyLike = Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey" | "isComposing">;

/**
 * `inside`: the key was pressed with the focus inside the review block.
 * `editable`: the focus is in a text field, where letters belong to the field.
 * Esc decides a request, so it only counts from inside the review, never from elsewhere on the page.
 */
export function reviewKey(event: KeyLike, context: { inside: boolean; editable: boolean }): ReviewKey | undefined {
  if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return undefined;
  if (event.key === "Escape") return context.inside ? "cancel" : undefined;
  if (context.editable) return undefined;
  return event.key === "a" ? "allow" : event.key === "d" ? "deny" : event.key === "n" ? "next" : undefined;
}

/**
 * What Esc and its button do, as the terminal does: deny every pending request in the queue, then stop the
 * current turn. The protocol has no single action for that, so the web sends the calls one after the other:
 * the label names exactly these two steps, in this order, and `escapeAll` runs exactly them.
 */
export const escapePlan = ["deny_all", "cancel_turn"] as const;
export const escapeLabel = "Deny all, stop turn";
export const escapeTitle = "Esc inside this block denies every pending request in the queue, then stops the current turn, as in the terminal. [d] Deny decides only the request shown; × Hide closes without deciding.";

/**
 * A paired device cannot decide a whole queue or stop a turn with its scoped grant, so its Esc stays what it
 * sends: `cancel_request`, which goes out as `defer` and is receipted as cancelled. It is not a denial.
 */
export const escapeAction = "cancel_request" as const;
export const scopedEscapeLabel = "Cancel request";
export const scopedEscapeTitle = "Esc inside this block cancels the request shown here. It is not a denial: use [d] Deny for that, or × Hide to close without deciding.";

/** The group or request to deny next: groups first, then requests that are in no group. `undefined` when the queue is empty. */
export function nextDenial(snapshot: Pick<ApprovalSnapshot, "state" | "groups" | "requests"> | undefined): ApprovalSelection | undefined {
  if (snapshot?.state !== "ready") return undefined;
  const group = snapshot.groups[0];
  if (group) return { kind: "group", id: group.id };
  const grouped = new Set(snapshot.groups.flatMap(({ members }) => members));
  const request = snapshot.requests.find(({ id }) => !grouped.has(id));
  return request ? { kind: "requests", ids: [request.id] } : undefined;
}

/**
 * Esc in the review: deny everything pending, and only when the queue is empty stop the turn. If a denial
 * fails the turn keeps running, so the person can look at what is left.
 */
export async function escapeAll(steps: { denyAll: () => Promise<boolean>; stopTurn: () => boolean }): Promise<"stopped" | "denied" | "unfinished"> {
  if (!(await steps.denyAll())) return "unfinished";
  return steps.stopTurn() ? "stopped" : "denied";
}

const text = (value: unknown, max = 300): string | undefined =>
  typeof value === "string" && value ? safeText(value.length > max ? value.slice(0, max) + "…" : value) : undefined;
const record = (value: unknown): Record<string, unknown> | undefined =>
  value !== null && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
const shortId = (value: unknown) => typeof value === "string" ? value.slice(0, 8) : undefined;

/**
 * The audit record of one request as label and value rows, read defensively: the record is the runtime's own
 * struct, so a missing or unexpected field is skipped, never guessed. Every string is cleaned and masked, cut at 300.
 */
export function auditRows(audit: Readonly<Record<string, unknown>> | undefined): ReadonlyArray<readonly [string, string]> {
  if (!audit) return [];
  const rows: [string, string][] = [];
  const add = (label: string, value: string | undefined) => { if (value) rows.push([label, value]); };
  add("tier", text(audit.tier));
  const policy = record(audit.policy);
  add("rule", text(policy?.rule_id, 400));
  add("policy", text(typeof policy?.snapshot_id === "string" ? policy.snapshot_id.slice(0, 24) : undefined));
  const provenance = record(audit.provenance);
  const origin = text(provenance?.path_origin);
  add("path", text(provenance?.path) && (text(provenance?.path) + (origin ? ` (${origin})` : "")));
  add("workspace", text(provenance?.workspace_root));
  add("repository", text(provenance?.repository_root));
  if (provenance?.network === true) add("network", "yes");
  const hops = Array.isArray(audit.escalation_path) ? audit.escalation_path.slice(0, 8) : [];
  for (const hop of hops) {
    const fields = record(hop);
    if (!fields) continue;
    const parts = [text(record(fields.target)?.kind), text(fields.action), text(record(fields.actor)?.kind), text(fields.reason, 120), text(fields.at)];
    add("escalation", parts.filter(Boolean).join(" · "));
  }
  add("run", shortId(audit.requesting_run_id));
  add("parent run", shortId(audit.parent_run_id));
  if (Array.isArray(audit.group_ids) && audit.group_ids.length) add("groups", String(audit.group_ids.length));
  add("at", text(audit.at));
  return rows;
}

/** The label of the allow button: a group is allowed as a whole, with its size. */
export function allowLabel(selected: { selection: ApprovalSelection; requests: readonly unknown[] } | undefined, action: ApprovalAction): string {
  if (action === "allow_tool") return "Allow same tool";
  if (action === "allow_path") return "Allow same path";
  return selected?.selection.kind === "group" ? `Allow all ${selected.requests.length}` : "Allow once";
}

/** Groups first, then single requests: the order of the queue list. */
export function queueItems(snapshot: Pick<ApprovalSnapshot, "groups" | "requests"> | undefined): ApprovalSelection[] {
  if (!snapshot) return [];
  return [
    ...snapshot.groups.map((group): ApprovalSelection => ({ kind: "group", id: group.id })),
    ...snapshot.requests.map((request): ApprovalSelection => ({ kind: "requests", ids: [request.id] })),
  ];
}

const same = (a: ApprovalSelection, b: ApprovalSelection) =>
  a.kind === "group" ? b.kind === "group" && a.id === b.id : b.kind === "requests" && a.ids[0] === b.ids[0];

export function queuePosition(items: readonly ApprovalSelection[], current: ApprovalSelection | undefined): { index: number; total: number } {
  const at = current ? items.findIndex(item => same(item, current)) : -1;
  return { index: at + 1, total: items.length };
}

/** The next queued item after the one on screen, wrapping to the first; undefined when nothing else is queued. */
export function nextSelection(items: readonly ApprovalSelection[], current: ApprovalSelection | undefined): ApprovalSelection | undefined {
  if (items.length < 2 || !current) return undefined;
  const at = items.findIndex(item => same(item, current));
  return at < 0 ? undefined : items[(at + 1) % items.length];
}

export type ScopeTab = { action: "allow_once" | "allow_tool" | "allow_path"; label: string; title: string };

/** Scope choices for one request: the current call always, same tool and same path only when the owner grants them. */
export function scopeTabs(single: PendingApproval | undefined, widen: boolean): ScopeTab[] {
  const tabs: ScopeTab[] = [{ action: "allow_once", label: "Current call", title: "Only the pending selection" }];
  if (widen && single?.sameToolGrant) tabs.push({ action: "allow_tool", label: "Same tool", title: "Same tool in this run, within this grant’s authority" });
  if (widen && single?.sameToolGrant && single.samePathGrant) tabs.push({ action: "allow_path", label: "Same path", title: "Same tool and workspace path in this run, within this grant’s authority" });
  return tabs;
}

/** Text tab as drawn in the terminal UI: "[x] Current call". */
export const tabText = (label: string, on: boolean) => (on ? "[x] " : "[ ] ") + label;

const receiptText: Readonly<Record<ApprovalAction, string>> = {
  allow_once: "Approval recorded · Call may now execute",
  allow_tool: "Same-tool approval recorded · Current run only",
  allow_path: "Same-path approval recorded · Current run only",
  deny: "Denial recorded",
  cancel_request: "Approval request cancelled",
};

/**
 * The line that says what became of the last decision. One function feeds the rail section and the
 * receipt beside the dock, so the two always agree.
 */
export function decisionFeedback(view: Pick<ApprovalView, "sending" | "checking" | "pending" | "notice">): string | undefined {
  if (view.sending) return "Sending decision…";
  if (view.checking) return "Checking decision…";
  if (view.pending) return "Decision unconfirmed.";
  switch (view.notice?.state) {
    case "settled": return receiptText[view.notice.receipt.action];
    case "unknown": return "Decision unconfirmed. Review the current queue.";
    case "not_sent": return "Decision wasn’t sent.";
    case "capacity": return "Check earlier decisions before sending another.";
    default: return undefined;
  }
}

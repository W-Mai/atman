import type { ApprovalSelection, ApprovalSnapshot, PendingApproval } from "../src/approvals.ts";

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

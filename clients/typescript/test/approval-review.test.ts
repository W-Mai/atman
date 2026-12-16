import { expect, test } from "bun:test";
import { nextSelection, queueItems, queuePosition, reviewKey, scopeTabs, tabText } from "../web/approval-review.ts";

const key = (k: string, extra: object = {}) => ({ key: k, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, isComposing: false, ...extra });
const field = { inside: false, editable: true };
const page = { inside: false, editable: false };
const review = { inside: true, editable: false };

test("a, d and n decide or move from anywhere outside a text field", () => {
  expect(reviewKey(key("a"), page)).toBe("allow");
  expect(reviewKey(key("d"), page)).toBe("deny");
  expect(reviewKey(key("n"), review)).toBe("next");
  expect(reviewKey(key("a"), field)).toBeUndefined();
  expect(reviewKey(key("a", { ctrlKey: true }), page)).toBeUndefined();
  expect(reviewKey(key("a", { isComposing: true }), page)).toBeUndefined();
  expect(reviewKey(key("x"), page)).toBeUndefined();
});

test("Esc cancels the request from the review, the page and the message box, as the terminal does", () => {
  expect(reviewKey(key("Escape"), review)).toBe("cancel");
  expect(reviewKey(key("Escape"), page)).toBe("cancel");
  expect(reviewKey(key("Escape"), { ...field, ownField: false })).toBe("cancel");
});

test("Esc in a text field outside the message box is that field's own: it does not cancel, deny or stop", async () => {
  const { fieldOwnsEscape } = await import("../web/approval-review.ts");
  const node = (inComposer: boolean, inField: boolean) => ({
    closest: (selector: string) => (selector === ".composer-slot" ? inComposer : inField) ? {} : null,
  }) as never;
  expect(fieldOwnsEscape(node(false, true))).toBe(true);   // rail search, filters, form fields
  expect(fieldOwnsEscape(node(true, true))).toBe(false);   // the message box keeps the terminal's Esc
  expect(fieldOwnsEscape(node(false, false))).toBe(false); // the page and the review itself
  expect(fieldOwnsEscape(null)).toBe(false);
  expect(reviewKey(key("Escape"), { inside: false, editable: true, ownField: true })).toBeUndefined();
  expect(reviewKey(key("Escape"), { inside: false, editable: true, ownField: false })).toBe("cancel");
});

const snapshot = { groups: [{ id: "g1" }], requests: [{ id: "r1" }, { id: "r2" }] } as never;

test("the queue lists groups first and next wraps around", () => {
  const items = queueItems(snapshot);
  expect(items).toEqual([{ kind: "group", id: "g1" }, { kind: "requests", ids: ["r1"] }, { kind: "requests", ids: ["r2"] }]);
  expect(queuePosition(items, { kind: "requests", ids: ["r1"] })).toEqual({ index: 2, total: 3 });
  expect(nextSelection(items, { kind: "requests", ids: ["r2"] })).toEqual({ kind: "group", id: "g1" });
  expect(nextSelection(items.slice(0, 1), items[0])).toBeUndefined();
  expect(nextSelection(items, undefined)).toBeUndefined();
  expect(queueItems(undefined)).toEqual([]);
});

test("scope tabs offer wider scopes only when the owner grants them", () => {
  const labels = (single: object | undefined, widen: boolean) => scopeTabs(single as never, widen).map(tab => tab.label);
  expect(labels({ sameToolGrant: true, samePathGrant: "src" }, true)).toEqual(["Current call", "Same tool", "Same path"]);
  expect(labels({ sameToolGrant: true }, true)).toEqual(["Current call", "Same tool"]);
  expect(labels({ sameToolGrant: false, samePathGrant: "src" }, true)).toEqual(["Current call"]);
  expect(labels({ sameToolGrant: true }, false)).toEqual(["Current call"]);
  expect(labels(undefined, true)).toEqual(["Current call"]);
  expect(tabText("Same tool", true)).toBe("[x] Same tool");
  expect(tabText("Same tool", false)).toBe("[ ] Same tool");
});

test("a waiting form or compact review moves to the wide block, and the rail keeps it otherwise", async () => {
  const { readFileSync } = await import("node:fs");
  const bench = readFileSync(new URL("../web/Workbench.svelte", import.meta.url), "utf8");
  expect(bench).toContain("{#if interactions && !interactions.attention}");
  expect(bench).toContain("<InteractionPanel wide view={interactions}");
  expect(bench).toContain("{#if approvals?.review || interactions?.attention || (approvals && decisionFeedback(approvals))}");
  const panel = readFileSync(new URL("../web/InteractionPanel.svelte", import.meta.url), "utf8");
  // Both blocks listen for a and d; the compact review claims its own presses first.
  expect(panel).toContain("event.stopPropagation();");
  expect(panel).toContain('if (event.key !== "a" && event.key !== "d") return;');
});

test("the receipt beside the dock says what became of the decision, in the same words as the rail", async () => {
  const { decisionFeedback } = await import("../web/approval-review.ts");
  const view = (over: object) => ({ sending: false, checking: false, pending: false, notice: undefined, ...over }) as never;
  expect(decisionFeedback(view({}))).toBeUndefined();
  expect(decisionFeedback(view({ sending: true }))).toBe("Sending decision…");
  expect(decisionFeedback(view({ checking: true, pending: true }))).toBe("Checking decision…");
  expect(decisionFeedback(view({ pending: true }))).toBe("Decision unconfirmed.");
  expect(decisionFeedback(view({ notice: { state: "settled", receipt: { action: "allow_once" } } }))).toBe("Approval recorded · Call may now execute");
  expect(decisionFeedback(view({ notice: { state: "settled", receipt: { action: "deny" } } }))).toBe("Denial recorded");
  expect(decisionFeedback(view({ notice: { state: "unknown" } }))).toBe("Decision unconfirmed. Review the current queue.");
  expect(decisionFeedback(view({ notice: { state: "not_sent" } }))).toBe("Decision wasn’t sent.");
  const { readFileSync } = await import("node:fs");
  const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
  // The dock shows the receipt when the review is gone, and the rail section uses the same function.
  expect(read("Workbench.svelte")).toContain("(approvals && decisionFeedback(approvals))");
  expect(read("Workbench.svelte")).toContain("<ApprovalReceipt view={approvals}");
  expect(read("ApprovalActivity.svelte")).toContain("decisionFeedback(view)");
  expect(read("ApprovalReceipt.svelte")).toContain("Check receipt");
});

test("Esc is named for what it does: deny all pending, then stop the turn; a paired device keeps cancel request", async () => {
  const { escapeAction, escapeLabel, escapeTitle, scopedEscapeLabel, scopedEscapeTitle } = await import("../web/approval-review.ts");
  const { readFileSync } = await import("node:fs");
  const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
  const block = read("ApprovalReview.svelte");
  const bench = read("Workbench.svelte");
  const wire = readFileSync(new URL("../src/approvals.ts", import.meta.url), "utf8");
  // The label names the two steps `denyAll` runs, in this order.
  expect(escapeLabel).toBe("Deny all, stop turn");
  expect(escapeLabel.toLowerCase().indexOf("deny")).toBeLessThan(escapeLabel.toLowerCase().indexOf("stop"));
  expect(escapeTitle).toMatch(/denies every pending request.*then stops the current turn/);
  const run = bench.slice(bench.indexOf("function escapeApproval"), bench.indexOf("function checkApproval"));
  expect(run).toContain("approvalActions?.denyAll(view, () => {");
  expect(run).toContain('issue(current, "cancel_turn")');
  // The stop is only asked for when the activity view may control the turn and the owner allows `cancel_turn`.
  expect(run).toContain("!current?.canControl || !current.observed?.allowed_actions.includes(\"cancel_turn\")");
  expect(run.indexOf("denyAll")).toBeLessThan(run.indexOf("cancel_turn"));
  expect(bench).toContain("escape={escapeApproval}");
  // The block shows the label for an operator and the old one for a paired device, and Esc and the button share one path.
  expect(block).toContain("[Esc] {scoped ? scopedEscapeLabel : escapeLabel}");
  expect(block).toContain("onclick={esc}");
  expect(block).toContain('key === "cancel") esc()');
  expect(block).toContain("if (scoped) issue(view, escapeAction); else escape(view);");
  expect(block).not.toContain('decide("cancel_request")');
  // A paired device still sends cancel_request, which the client sends as `defer`, never as a denial.
  expect(escapeAction).toBe("cancel_request");
  expect(wire).toContain('cancel_request: "defer"');
  expect(scopedEscapeLabel).toBe("Cancel request");
  expect(`${scopedEscapeLabel} ${scopedEscapeTitle}`).not.toMatch(/deny all|denies/i);
  // An operator token takes the whole-queue path; only a paired device's grant (`currentCallOnly`) is scoped.
  expect(block).toContain("const scoped = $derived(view.currentCallOnly);");
  // A group shows its members before the requests, with their count.
  expect(block).toContain('{#if selected.selection.kind === "group"}');
  expect(block).toContain("Members · {selected.requests.length}");
  expect(block).toContain("{#each selected.requests as member (member.id)}");
  // The shell's Esc handler asks escapeAction (order tested in escape-action.test.ts) and leaves the key to the review.
  expect(bench).toContain("reviewOwnsKey: Boolean(approvals?.review && approvals.canDecide)");
  expect(reviewKey(key("Escape"), { inside: false, editable: false })).toBe("cancel");
  expect(reviewKey(key("Escape"), { inside: true, editable: true })).toBe("cancel");
  expect(reviewKey(key("Escape", { shiftKey: true }), review)).toBeUndefined();
  expect(reviewKey(key("Escape", { isComposing: true }), review)).toBeUndefined();
});

test("cross-session and cross-project approvals offer Target session scope for operators and hide tool/path scopes", async () => {
  const { allowLabel, scopeTabs } = await import("../web/approval-review.ts");
  const single = {
    id: "01960000-0000-7000-8000-000000000001",
    revision: 1,
    requestingRun: "01960000-0000-7000-8000-000000000002",
    tool: "flow.interject",
    tier: "zero" as const,
    sameToolGrant: true,
    samePathGrant: "src/main.rs",
    sessionFlowGrant: true,
    review: {
      intent: "Send interjection to another session",
      risks: ["cross_project" as const],
      network: false,
      targets: [],
      incomplete: false,
      flow_access: {
        target_kind: "flow",
        target_session_id: "01960000-0000-7000-8000-000000000020",
        target_instance_id: "01960000-0000-7000-8000-000000000021",
        target_session_title: "Backend API",
        source_project: "/workspace/frontend",
        target_project: "/workspace/backend",
        actions: ["send"],
        remembered_actions: ["discover", "read_output", "send", "watch"],
        cross_project: true,
      },
    },
  };

  const operatorTabs = scopeTabs(single, true);
  expect(operatorTabs.map(t => t.action)).toEqual(["allow_once", "allow_session"]);
  expect(allowLabel({ selection: { kind: "requests", ids: [single.id] }, requests: [single] }, "allow_session"))
    .toBe("Allow for target session");

  // Paired devices (`widen = false`) only receive Current call.
  const deviceTabs = scopeTabs(single, false);
  expect(deviceTabs.map(t => t.action)).toEqual(["allow_once"]);
});

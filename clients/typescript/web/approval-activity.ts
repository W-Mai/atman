import { ClientError } from "../src/index.ts";
import type { FlowClient } from "../src/index.ts";
import type {
  ApprovalAcknowledgement,
  ApprovalAction,
  ApprovalSelection,
  ApprovalSnapshot,
  PendingApproval,
  ScopedApprovalCommand,
} from "../src/approvals.ts";
import { maxPendingApprovals, type ApprovalReceipts } from "./approval-receipts.ts";
import { escapeMessage, nextDenial, queueItems, type EscapeOutcome } from "./approval-review.ts";

type Flow = Pick<FlowClient, "address" | "approvals">;
export type ApprovalTarget = Readonly<{ flow: Flow; label: string }>;
type Notice =
  | { readonly state: "settled"; readonly receipt: ApprovalAcknowledgement }
  | { readonly state: "unknown" | "not_sent" | "capacity" }
  | { readonly state: "escaped"; readonly message: string };
type Seal = Readonly<{
  selection: ApprovalSelection;
  revisionKey: string;
  requests: readonly PendingApproval[];
  label: string;
}>;

export type ApprovalView = Readonly<{
  key: string;
  label: string;
  snapshot: ApprovalSnapshot | undefined;
  notice: Notice | undefined;
  review: Seal | undefined;
  reading: boolean;
  sending: boolean;
  checking: boolean;
  pending: boolean;
  currentCallOnly: boolean;
  failed: boolean;
  attention: boolean;
  writable: boolean;
  canDecide: boolean;
}>;

const keyOf = ({ address }: Flow) => `${address.session_id}/${address.instance_id}`;
/** The most decisions one deny-all sends: the owner lists at most 64 requests, so more means the queue is not draining. */
const maxDenials = 128;
const actions = new Set<ApprovalAction>(["allow_once", "allow_tool", "allow_path", "allow_session", "deny", "cancel_request"]);

function seal(snapshot: ApprovalSnapshot, selection: ApprovalSelection): Seal | undefined {
  if (selection.kind === "group") {
    const group = snapshot.groups.find(({ id }) => id === selection.id);
    if (!group) return;
    const rows = new Map(snapshot.requests.map((row) => [row.id, row]));
    const members = group.members.map((id) => rows.get(id));
    if (!members.every((member) => member !== undefined)) return;
    return {
      selection: { kind: "group", id: group.id },
      revisionKey: JSON.stringify([group.id, group.revision,
        ...members.map(({ id, revision, requestingRun, toolUseId }) => [id, revision, requestingRun, toolUseId])]),
      requests: members,
      label: group.label || "Approval group",
    };
  }
  // Multi-request authorization uses a displayed group; single rows retain their own exact revision.
  if (selection.ids.length !== 1) return;
  const member = snapshot.requests.find(({ id }) => id === selection.ids[0]);
  if (!member) return;
  return {
    selection: { kind: "requests", ids: [member.id] },
    revisionKey: JSON.stringify([member.id, member.revision, member.requestingRun, member.toolUseId, member.sameToolGrant, member.samePathGrant, member.sessionFlowGrant]),
    requests: [member],
    label: member.review.intent || member.tool || "Tool call",
  };
}

/** Observe the verified focused Flow without owning its permission client or execution. */
export class ApprovalActivity {
  #target: ApprovalTarget | undefined;
  #connection: AbortController | undefined;
  #read: AbortController | undefined;
  #delayed: ReturnType<typeof setTimeout> | undefined;
  #dirty = false;
  #snapshot: ApprovalSnapshot | undefined;
  #retiredSnapshot: ApprovalSnapshot | undefined;
  #review: Seal | undefined;
  /** Requests the person hid with × Hide; the review opens again only for a new request. */
  #hidden = new Set<string>();
  #failed = false;
  #command = false;
  #receipts: ApprovalReceipts | undefined;
  #view: ApprovalView | undefined;
  #viewGeneration = 0;
  #operations = new Map<string, "sending" | "checking">();
  #notices = new Map<string, Notice>();

  constructor(private readonly present: (view: ApprovalView | undefined) => void) {}

  connect(command: boolean | ApprovalReceipts): void {
    this.disconnect();
    this.#connection = new AbortController();
    this.#command = command !== false;
    this.#receipts = typeof command === "boolean" ? undefined : command;
  }

  disconnect(): void {
    this.#connection?.abort();
    this.#connection = undefined;
    this.#command = false;
    this.#receipts = undefined;
    this.#operations.clear();
    this.#notices.clear();
    this.select(undefined);
  }

  select(target: ApprovalTarget | undefined): void {
    if (!this.#connection) target = undefined;
    if (target === this.#target) return;
    this.#read?.abort();
    this.#read = undefined;
    clearTimeout(this.#delayed);
    this.#delayed = undefined;
    this.#dirty = false;
    this.#target = target;
    this.#viewGeneration++;
    this.#snapshot = undefined;
    this.#retiredSnapshot = undefined;
    this.#review = undefined;
    this.#hidden.clear();
    this.#failed = false;
    if (!target) { this.#show(); return; }
    const command = this.#receipts?.get(target.flow.address);
    if (command && !this.#operations.has(keyOf(target.flow))) void this.#deliver(target, "checking", command);
    this.refresh();
  }

  reviewTool(flow: Flow, view: ApprovalView, request: PendingApproval): ApprovalView | undefined {
    if (!request.toolCallKey || this.#snapshot?.requests.filter(({ toolCallKey }) => toolCallKey === request.toolCallKey).length !== 1) return;
    return this.reviewRequest(flow, view, request);
  }

  reviewRequest(flow: Flow, view: ApprovalView, request: PendingApproval): ApprovalView | undefined {
    if (flow !== this.#target?.flow || view !== this.#view || this.#snapshot?.state !== "ready" ||
        !this.#snapshot.requests.includes(request)) return;
    if (this.review(view, { kind: "requests", ids: [request.id] })) return this.#view;
  }

  refresh(): void {
    const target = this.#target;
    if (!target || !this.#connection) return;
    clearTimeout(this.#delayed);
    this.#delayed = undefined;
    if (this.#operations.get(keyOf(target.flow)) === "sending") return;
    if (this.#read) {
      this.#dirty = true;
      return;
    }
    void this.#inspect(target);
  }

  invalidate(flow: Flow): void {
    if (flow !== this.#target?.flow) return;
    // The debounced refresh retires only this tab's observation. The broker request stays live.
    if (this.#read) this.#dirty = true;
    else if (this.#delayed === undefined) this.#delayed = setTimeout(() => this.refresh(), 150);
  }

  review(view: ApprovalView, selection: ApprovalSelection): boolean {
    if (view !== this.#view || this.#failed || this.#snapshot?.state !== "ready" || this.#snapshot === this.#retiredSnapshot) return false;
    const review = seal(this.#snapshot, selection);
    if (!review) return false;
    this.#review = review;
    this.#show();
    return true;
  }

  dismiss(view: ApprovalView): void {
    if (view !== this.#view || !this.#review) return;
    // Hide means "not now" for everything queued at this moment; only a request that arrives later opens it again.
    for (const { id } of this.#snapshot?.requests ?? this.#review.requests) this.#hidden.add(id);
    this.#review = undefined;
    this.#show();
  }

  issue(view: ApprovalView, action: ApprovalAction): void {
    const { snapshot, review } = view;
    const target = this.#target;
    const connection = this.#connection;
    if (view !== this.#view || !target || !connection || !actions.has(action) || !view.canDecide ||
      !snapshot || !review || this.#operations.size >= maxPendingApprovals) return;
    if (action.startsWith("allow_") && review.requests.some(({ review }) => review.incomplete)) return;
    const key = keyOf(target.flow);
    const receipts = this.#receipts;
    if (receipts) {
      if (action === "allow_path" || action === "allow_tool" || action === "allow_session") return;
      try {
        const command = target.flow.approvals.prepareScoped(snapshot, review.selection, action, crypto.randomUUID());
        if (receipts.add(command)) {
          void this.#deliver(target, "sending", command);
          return;
        }
        this.#notice(key, { state: "capacity" });
      } catch {
        this.#notice(key, { state: "not_sent" });
      }
      this.#show();
      return;
    }
    void this.#deliver(target, "sending", undefined,
      () => target.flow.approvals.resolve(snapshot, review.selection, action, { signal: connection.signal }));
  }

  /**
   * Esc in the review, as the terminal does it: deny the groups and requests that were queued when Esc was
   * pressed, one decision at a time, then call `stopTurn` whatever happened to the denials. Each decision is read
   * against a fresh queue, so a request that changed meanwhile is decided as it now is; a request that arrived
   * after Esc is not denied. Only an operator token can do this; a paired device's scoped grant decides single
   * calls. The notice says how many were denied, how many are left, and whether the stop was sent. Resolves
   * `undefined` when nothing was done (a view that is out of date, a scoped grant, a connection that was replaced).
   */
  async denyAll(view: ApprovalView, stopTurn: () => boolean): Promise<EscapeOutcome | undefined> {
    const target = this.#target;
    const connection = this.#connection;
    if (view !== this.#view || !target || !connection || this.#receipts || !view.canDecide || this.#operations.size >= maxPendingApprovals) return undefined;
    const key = keyOf(target.flow);
    this.#read?.abort();
    this.#read = undefined;
    this.#dirty = false;
    this.#retiredSnapshot = this.#snapshot;
    this.#operations.set(key, "sending");
    this.#notices.delete(key);
    this.#show();
    const current = () => this.#connection === connection && !connection.signal.aborted;
    // The queue the person was looking at: only these are denied. `left` shrinks as they are gone from the queue.
    const left = new Set(view.snapshot?.state === "ready" ? view.snapshot.requests.map(({ id }) => id) : []);
    const issued = new Set<string>();
    const tried = new Set<string>();
    let denied = 0;
    let unread = false;
    let failed = false;
    let outcome: EscapeOutcome | undefined;
    try {
      const options = { signal: connection.signal };
      for (let step = 0; step < maxDenials; step++) {
        const snapshot = await target.flow.approvals.observe(options);
        if (snapshot.state !== "ready") { unread = true; break; }
        const present = new Set(snapshot.requests.map(({ id }) => id));
        for (const id of [...left]) {
          if (present.has(id)) continue;
          left.delete(id);
          if (issued.has(id)) denied++;
        }
        const selection = nextDenial(snapshot, left, tried);
        if (!selection) break;
        tried.add(JSON.stringify(selection)); // the owner may keep what was denied: do not offer it again
        const ids = selection.kind === "group" ? snapshot.groups.find(({ id }) => id === selection.id)?.members ?? [] : selection.ids;
        for (const id of ids) issued.add(id);
        await target.flow.approvals.resolve(snapshot, selection, "deny", options);
      }
    } catch {
      failed = true;
    }
    try {
      // The stop is the point of Esc: it goes out after a failed denial or an unreadable queue too.
      if (current()) {
        outcome = { denied, left: left.size, unread, failed, stopped: stopTurn() };
        this.#notice(key, { state: "escaped", message: escapeMessage(outcome) });
      }
    } finally {
      if (current()) {
        this.#operations.delete(key);
        if (this.#target && keyOf(this.#target.flow) === key) this.refresh();
      }
    }
    return outcome;
  }

  check(view: ApprovalView): void {
    const target = this.#target;
    if (!target || view !== this.#view || view.sending || view.checking) return;
    const command = this.#receipts?.get(target.flow.address);
    if (command) void this.#deliver(target, "checking", command);
  }

  dismissPending(view: ApprovalView): void {
    const target = this.#target;
    if (!target || view !== this.#view || view.sending || view.checking) return;
    const command = this.#receipts?.get(target.flow.address);
    if (command) {
      this.#receipts?.remove(command);
      this.#notices.delete(keyOf(target.flow));
      this.#show();
      this.refresh();
    }
  }

  #notice(key: string, notice: Notice): void {
    this.#notices.delete(key);
    this.#notices.set(key, notice);
    const oldest = this.#notices.keys().next().value;
    if (oldest !== undefined && this.#notices.size > maxPendingApprovals) this.#notices.delete(oldest);
  }

  async #deliver(target: ApprovalTarget, phase: "sending" | "checking", command?: ScopedApprovalCommand,
    resolve?: () => Promise<ApprovalAcknowledgement>): Promise<void> {
    const connection = this.#connection;
    const key = keyOf(target.flow);
    if (!connection || this.#operations.has(key)) return;
    if (phase === "sending") {
      // The displayed revision remains actionable during a refresh. Retire the read before the SDK consumes it.
      this.#read?.abort();
      this.#read = undefined;
      this.#dirty = false;
      this.#retiredSnapshot = this.#snapshot;
    }
    this.#operations.set(key, phase);
    this.#notices.delete(key);
    this.#show();
    const current = () => this.#connection === connection && !connection.signal.aborted;
    try {
      const options = { signal: connection.signal };
      const receipt = command ? await (phase === "sending" ? target.flow.approvals.applyScoped(command, options)
        : target.flow.approvals.scopedStatus(command, options)) : await resolve?.();
      if (!current()) return;
      if (receipt) {
        if (command) this.#receipts?.remove(command);
        this.#notice(key, { state: "settled", receipt });
      } else this.#notice(key, { state: "unknown" });
    } catch (error) {
      if (!current()) return;
      const unsent = phase === "sending" && error instanceof ClientError && error.outcome === "not_sent";
      if (command && unsent) this.#receipts?.remove(command);
      this.#notice(key, { state: unsent ? "not_sent" : "unknown" });
    } finally {
      if (current()) {
        this.#operations.delete(key);
        if (this.#target && keyOf(this.#target.flow) === key) {
          if (phase === "sending") this.refresh();
          else this.#show();
        }
      }
    }
  }

  #show(): void {
    const target = this.#target;
    if (!target) {
      this.#view = undefined;
    } else {
      const key = keyOf(target.flow);
      const snapshot = this.#snapshot;
      const operation = this.#operations.get(key);
      const reading = this.#read !== undefined;
      const pending = this.#receipts?.get(target.flow.address) !== undefined;
      const writable = this.#command && snapshot?.decisionReceipts === true;
      this.#view = Object.freeze({
        key: `${key}/${this.#viewGeneration}`, label: target.label, snapshot, reading, pending,
        sending: operation === "sending", checking: operation === "checking", currentCallOnly: this.#receipts !== undefined,
        notice: this.#notices.get(key),
        review: this.#review,
        failed: this.#failed,
        attention: !this.#failed && snapshot?.state === "ready" && snapshot.requests.length > 0,
        writable,
        canDecide: writable && snapshot !== this.#retiredSnapshot && this.#review !== undefined && !operation && !pending && !this.#failed,
      });
    }
    this.present(this.#view);
  }

  /**
   * A pending request opens its review at once, as the terminal opens its approval bar: the first queued group or
   * request that was not hidden. Nothing opens again for a queue the person already hid.
   */
  #firstUnseen(snapshot: ApprovalSnapshot): Seal | undefined {
    if (snapshot.state !== "ready") return undefined;
    const present = new Set(snapshot.requests.map(({ id }) => id));
    for (const id of this.#hidden) if (!present.has(id)) this.#hidden.delete(id);
    for (const selection of queueItems(snapshot)) {
      const sealed = seal(snapshot, selection);
      if (sealed?.requests.some(({ id }) => !this.#hidden.has(id))) return sealed;
    }
    return undefined;
  }

  async #inspect(target: ApprovalTarget): Promise<void> {
    const read = new AbortController();
    this.#read = read;
    this.#show();
    try {
      const snapshot = await target.flow.approvals.observe({ signal: read.signal });
      if (this.#read !== read) return;
      this.#snapshot = snapshot;
      this.#retiredSnapshot = undefined;
      this.#failed = false;
      if (this.#review !== undefined) {
        const replacement = snapshot.state === "ready" ? seal(snapshot, this.#review.selection) : undefined;
        this.#review = replacement?.revisionKey === this.#review.revisionKey ? replacement : undefined;
      }
      this.#review ??= this.#firstUnseen(snapshot);
    } catch {
      if (this.#read !== read) return;
      this.#snapshot = undefined;
      this.#review = undefined;
      this.#failed = true;
    } finally {
      if (this.#read === read) {
        this.#read = undefined;
        this.#show();
        if (this.#dirty) {
          this.#dirty = false;
          this.invalidate(target.flow);
        }
      }
    }
  }
}

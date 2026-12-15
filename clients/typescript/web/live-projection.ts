import type { Dtos, DurableCursor } from "../src/index.ts";
import { classifyRuntimeUserMessage, type DeliveryCard } from "./delivery.ts";

type Address = Dtos["FlowAddress"];
type Head = Dtos["HistoryHead"];
export type Cursor = DurableCursor;
export type Lease = Dtos["InputTurn"];
type ItemId = Dtos["ConversationItemId"];
export type Part = Dtos["ConversationPart"];
export type Item = Dtos["ConversationItem"];
type DraftId = Dtos["FlowDraftId"];
export type DraftCall = Dtos["FlowDraftCall"];
export type DraftSnapshot = Dtos["FlowDraftSnapshot"];
type QuestionSnapshot = Dtos["QuestionDraftSnapshot"];
type QuestionPosition = Dtos["QuestionPosition"];
type Position = Cursor | QuestionPosition;
export type Input = {
  flow: Address;
  head: Head;
  cursor: Cursor;
  items: readonly Item[];
  // These are exact checkpoints verified as ancestors of cursor, not a sequence range.
  verifiedCheckpoints?: readonly Cursor[];
  snapshot?: DraftSnapshot | null | undefined;
  workDetails?: Pick<ReadonlySet<string>, "has">;
};
type TemporaryInput = {
  flow: Address;
  temporary: QuestionPosition;
  items: readonly Item[];
  verifiedCheckpoints?: readonly QuestionPosition[];
  snapshot?: QuestionSnapshot | undefined;
};
export type Unit = {
  key: string;
  parts: readonly Part[];
  origin: "durable" | "live";
  final: boolean;
  assistantText?: true;
  thinkingDone?: true;
  truncated: boolean;
  authoredItem?: Item;
  deferred?: Item;
};
export type ToolResultLink = { unit: string; part: Extract<Part, {kind: "tool_result"}> };
export type Row =
  | { kind: "item"; key: string; item: Item; units: Unit[] }
  | { kind: "delivery"; key: string; delivery: DeliveryCard }
  | { kind: "work"; key: string; lease: Lease; units: Unit[]; results?: Map<string, ToolResultLink | undefined>; folded: boolean; summary?: string; running?: true; completeStart?: true; arriving?: true }
  | { kind: "final"; key: string; lease: Lease; publication: string; units: Unit[] };
type DraftUnit = Unit & { live: DraftId; lease: string; run: string; publication: string | undefined };
type DurableUnit = Unit & { ordinals: (number | null)[] };
export type State = {
  source: string;
  sequence: number;
  lane: string | undefined;
  revision: number | undefined;
  displayed: Map<string, DraftUnit>;
  aliases: Map<string, string>;
  temporarySnapshot: QuestionSnapshot | undefined;
};

const key = (...fields: (number | string)[]) => JSON.stringify(fields);
const addressKey = (a: Address) => key(a.session_id, a.instance_id);
export const leaseKey = (l: Lease) => key(addressKey(l.flow), l.turn, l.run, l.epoch);
const historyKey = (c: Position) => "journal_id" in c
  ? key(c.journal_id) : key(c.host_generation, c.flow_id);
const positionKey = (c: Position) => key(historyKey(c), c.sequence, c.digest);
const ownerKey = (edition: Dtos["FlowDraftEdition"]) => key(edition.host_generation, edition.worker_incarnation);
const itemKey = (i: ItemId) => key(i.commit, i.fact, i.item, i.message);
const draftKey = (id: DraftId) => key(id.call, id.attempt, id.part);

function draftUnits(call: DraftCall, lane: string, publication?: string): DraftUnit[] {
  const units: DraftUnit[] = [];
  for (let start = 0; start < call.parts.length;) {
    const first = call.parts[start]!;
    const body = first.body;
    let end = start + 1;
    if (body.kind === "tool") {
      while (call.parts[end]?.body.kind === "tool") end++;
    }
    const group = call.parts.slice(start, end);
    start = end;
    if (group.some(({ id }) => id.call !== call.id || id.attempt !== call.attempt)) continue;
    if (body.kind === "final_answer" && publication === undefined) continue;
    const live = first.id;
    units.push({
      key: key("live", lane, draftKey(live)),
      origin: "live",
      assistantText: true,
      ...(body.kind === "thinking" && end < call.parts.length ? {thinkingDone: true as const} : {}),
      final: body.kind === "final_answer",
      live,
      lease: leaseKey(call.lease),
      run: call.run,
      publication,
      truncated: group.some(({ body: value }) => value.kind === "tool"
        ? value.name.truncated || value.call_id.truncated
        : value.value.truncated),
      parts: group.map(({ body: value }) => value.kind === "tool"
        ? { kind: "tool_call", name: value.name.text, ...(value.action_label ? {action_label: value.action_label} : {}),
          ...(!value.call_id.truncated && !value.name.truncated && value.approval_key
            ? { approval_key: value.approval_key } : {}) }
        : { kind: value.kind === "final_answer" ? "text" : value.kind, text: value.value.text }),
    });
  }
  return units;
}

function durableUnits(item: Item, id: string): DurableUnit[] {
  if (item.body.kind === "deferred") return [{
    key: key("deferred", id), origin: "durable", parts: [], ordinals: [], deferred: item,
    truncated: true, final: item.work?.role === "final_answer",
  }];
  const { parts } = item.body;
  const units: DurableUnit[] = [];
  for (let start = 0; start < parts.length;) {
    let end = start + 1;
    if (parts[start]!.kind === "tool_call") {
      while (parts[end]?.kind === "tool_call") end++;
    }
    units.push({
      key: key("durable", id, start),
      origin: "durable",
      ...(item.body.role === "assistant" ? { assistantText: true as const } : {}),
      final: item.work?.role === "final_answer" && parts[start]!.kind === "text",
      truncated: false,
      parts: parts.slice(start, end),
      ordinals: Array.from({ length: end - start }, (_, i) => item.source_parts?.[start + i] ?? null),
    });
    start = end;
  }
  return units;
}

// Match only a single preceding call and a single committed result in this Work.
function toolResults(units: readonly Unit[]) {
  const calls = new Set<string>();
  const results = new Map<string, ToolResultLink | undefined>();
  for (const unit of units) for (const part of unit.parts) {
    if (part.kind === "tool_call" && part.approval_key) {
      if (calls.has(part.approval_key)) results.set(part.approval_key, undefined);
      calls.add(part.approval_key);
    } else if (part.kind === "tool_result" && part.call_key && calls.has(part.call_key)) {
      results.set(part.call_key, results.has(part.call_key) ? undefined : {unit: unit.key, part});
    }
  }
  return results;
}

function exactPreview(live: DraftUnit, durable: DurableUnit, ordinals: readonly number[]): boolean {
  return !live.truncated && live.final === durable.final && live.parts.length === ordinals.length
    && durable.ordinals.length === ordinals.length
    && durable.ordinals.every((value, index) => value === ordinals[index])
    && durable.parts.every((part, index) => {
      const preview = live.parts[index];
      if (!preview || part.kind !== preview.kind) return false;
      if (part.kind === "tool_call" && preview.kind === "tool_call") return part.name === preview.name;
      return "text" in part && "text" in preview && part.text === preview.text;
    });
}

/** The runtime's own entry message: a user-role row that is not a user turn and carries the fixed JSON lead-in. */
export function hostEntry(item: Item): boolean {
  return classifyRuntimeUserMessage(item).kind === "hidden";
}

export function project(input: Input | TemporaryInput, previous?: State): { rows: Row[]; state: State } {
  const { flow, items } = input;
  const hasDetails = "temporary" in input ? undefined : input.workDetails;
  const boundary = "temporary" in input ? input.temporary : input.cursor;
  const source = "temporary" in input
    ? key(addressKey(flow), "temporary", input.temporary.host_generation)
    : key(addressKey(flow), input.head.branch, input.head.version, input.cursor.journal_id);
  const old = previous?.source === source ? previous : undefined;
  const checkpoints = new Set([boundary, ...(input.verifiedCheckpoints ?? [])]
    .filter(c => historyKey(c) === historyKey(boundary) && c.sequence <= boundary.sequence).map(positionKey));
  const received = input.snapshot;
  let evidence: { draft: DraftSnapshot | QuestionSnapshot; edition: Dtos["FlowDraftEdition"]; temporary?: QuestionSnapshot } | undefined;
  if ("temporary" in input) {
    const draft = input.snapshot;
    if (draft && input.temporary.flow_id === flow.instance_id &&
      draft.edition.host_generation === input.temporary.host_generation &&
      historyKey(draft.after) === historyKey(boundary))
      evidence = { draft, edition: draft.edition, temporary: draft };
  } else {
    const draft = input.snapshot;
    if (draft && addressKey(draft.flow) === addressKey(flow) && draft.head.branch === input.head.branch &&
      draft.head.version === input.head.version) evidence = { draft, edition: draft };
  }
  if (evidence && old?.lane === ownerKey(evidence.edition) && evidence.edition.revision < (old.revision ?? 0))
    evidence = undefined;
  const installed = evidence && checkpoints.has(positionKey(evidence.draft.after)) ? evidence : undefined;
  const retained = evidence?.temporary && evidence.draft.after.sequence > boundary.sequence &&
    old?.lane === ownerKey(evidence.edition) ? old.temporarySnapshot : undefined;
  const snapshot = installed?.draft ?? retained;
  const lane = installed ? ownerKey(installed.edition) : old?.lane;
  const previousDrafts = old && (!snapshot || old.lane === lane) ? old.displayed : new Map<string, DraftUnit>();
  const state: State = {
    source,
    sequence: boundary.sequence,
    lane,
    revision: installed?.edition.revision ?? old?.revision,
    displayed: new Map(),
    aliases: new Map(),
    temporarySnapshot: installed?.temporary ?? retained,
  };
  const rows: Row[] = [];
  const workRows = new Map<string, Extract<Row, { kind: "work" }>>();
  const finals = new Map<string, Extract<Row, { kind: "final" }>>();
  const getWork = (lease: Lease) => {
    const id = leaseKey(lease);
    let row = workRows.get(id);
    if (!row) {
      row = { kind: "work", key: key(source, "work", id), lease, units: [], folded: false };
      workRows.set(id, row);
      rows.push(row);
    }
    return row;
  };
  const finalKey = (lease: Lease, publication: string) => key(source, "final", leaseKey(lease), publication);
  const getFinal = (lease: Lease, publication: string) => {
    const id = finalKey(lease, publication);
    let row = finals.get(id);
    if (!row) {
      row = { kind: "final", key: id, lease, publication, units: [] };
      finals.set(id, row);
      rows.push(row);
    }
    return row;
  };
  const handoffs = new Map<string, (Dtos["FlowDraftHandoff"] | Dtos["QuestionDraftHandoff"])[]>();
  const witnessSource = evidence?.temporary && (!old?.lane || old.lane === ownerKey(evidence.edition))
    ? evidence.draft : snapshot;
  for (const witness of witnessSource?.handoffs ?? []) {
    if (witness.item.commit !== witness.receipt.sequence || !checkpoints.has(positionKey(witness.receipt))) continue;
    const id = itemKey(witness.item);
    const entries = handoffs.get(id) ?? [];
    entries.push(witness);
    handoffs.set(id, entries);
  }
  const admissions = new Set<string>();
  const incomplete = new Set<string>();
  const replaced = new Set<string>();
  const published = new Set<string>();
  for (const item of items) {
    const id = itemKey(item.id);
    const stableId = key(source, id);
    const owner = item.work;
    if (owner && item.body.kind === "deferred") incomplete.add(leaseKey(owner.lease));
    const userClass = classifyRuntimeUserMessage(item);
    if (userClass.kind === "hidden") continue;
    if (owner?.role === "invocation") admissions.add(leaseKey(owner.lease));
    if (userClass.kind === "delivery") {
      rows.push({ kind: "delivery", key: stableId, delivery: userClass.card });
      continue;
    }
    const units = durableUnits(item, stableId);
    const first = units[0];
    if (owner?.role === "work" && first && item.body.kind === "message" && item.body.role === "user")
      first.authoredItem = item;
    for (const unit of units) {
      let alias = old?.aliases.get(unit.key);
      if (owner?.publication) {
        for (const witness of handoffs.get(id) ?? []) {
          const lease = leaseKey(owner.lease);
          if (lease !== leaseKey(witness.lease) || witness.publication !== owner.publication) continue;
          for (const part of witness.parts) {
            const identity = draftKey(part.live);
            if (part.published_parts.length > 0 && part.published_parts.length === unit.ordinals.length
              && unit.ordinals.every((ordinal, index) => ordinal === part.published_parts[index])) {
              published.add(key(lease, witness.run, identity));
            }
            const live = previousDrafts.get(identity);
            if (alias || !live || replaced.has(live.key) || live.lease !== lease || live.run !== witness.run
              || (live.publication !== undefined && live.publication !== witness.publication)
              || !exactPreview(live, unit, part.published_parts)) continue;
            alias = live.key;
          }
        }
      }
      if (alias) {
        state.aliases.set(unit.key, alias);
        replaced.add(alias);
        unit.key = alias;
      }
    }
    if (owner?.role === "work") {
      const row = getWork(owner.lease);
      row.units.push(...units);
    } else if (owner?.role === "final_answer" && owner.publication) {
      const row = getWork(owner.lease);
      row.units.push(...units.filter(unit => !unit.final));
      row.folded = true;
      if (owner.summary) row.summary = owner.summary;
      if (old && item.id.commit > old.sequence) row.arriving = true;
      getFinal(owner.lease, owner.publication).units.push(...units.filter(unit => unit.final));
    } else {
      // The host's own entry message is not something the person said; the terminal drops Internal-origin messages
      // (history.rs:1044). The page carries no origin, so it is told by its fixed lead-in and by not being a user turn.
      if (!hostEntry(item)) rows.push({ kind: "item", key: stableId, item, units });
      if (owner?.role === "invocation" && hasDetails?.has(leaseKey(owner.lease))) getWork(owner.lease);
    }
  }
  const activeWork = snapshot?.work;
  if (snapshot && lane && activeWork && addressKey(activeWork.lease.flow) === addressKey(flow)) {
    const lease = leaseKey(activeWork.lease);
    const displayed = (units: DraftUnit[], target: Unit[]) => {
      for (const unit of units) {
        const identity = draftKey(unit.live);
        if (published.has(key(unit.lease, unit.run, identity)) || replaced.has(unit.key) || state.displayed.has(identity)) continue;
        state.displayed.set(draftKey(unit.live), unit);
        target.push(unit);
      }
    };
    const workUnits = snapshot.calls.filter(call => leaseKey(call.lease) === lease)
      .flatMap(call => draftUnits(call, lane));
    const final = snapshot.final_answer;
    const provisional = final && leaseKey(final.lease) === lease
      && !finals.has(finalKey(activeWork.lease, final.id))
      && !(activeWork.latest_final?.publication === final.id && checkpoints.has(positionKey(activeWork.latest_final.receipt)))
      ? draftUnits(final, lane, final.id) : [];
    const visibleFinal = provisional.filter(unit => unit.final);
    if (workUnits.length || provisional.length) {
      const row = getWork(activeWork.lease);
      displayed(workUnits, row.units);
      displayed(provisional.filter(unit => !unit.final), row.units);
      // Like the terminal UI (flow_view/live.rs, final_start): Work exists from the first non-empty final preview.
      if (final && visibleFinal.some(unit => unit.parts.some(part => part.kind === "text" && part.text !== ""))) {
        const previewing = old && [...old.displayed.values()].some(unit => unit.final && unit.lease === lease);
        if (old && !previewing && !row.folded) row.arriving = true;
        row.folded = true;
        displayed(visibleFinal, getFinal(activeWork.lease, final.id).units);
      }
    }
  }
  if (activeWork && snapshot?.active && leaseKey(activeWork.lease) === leaseKey(snapshot.active)) {
    const running = workRows.get(leaseKey(activeWork.lease));
    if (running && !running.folded) running.running = true;
  }
  for (const [lease, row] of workRows) {
    const results = toolResults(row.units);
    if (results.size) row.results = results;
    if (admissions.has(lease) && !incomplete.has(lease)) row.completeStart = true;
  }
  // A missing observation is not a replacement witness. Retain only the last displayed edition for the next trusted observation.
  if (received === undefined && old) state.displayed = old.displayed;
  const visibleRows = rows.filter(row => row.kind === "item" || row.kind === "delivery" || row.units.length > 0 ||
    (row.kind === "work" && hasDetails?.has(leaseKey(row.lease))));
  for (const row of visibleRows) {
    if (row.kind === "final") row.key = key(row.key, row.units[0]!.key);
  }
  return { rows: visibleRows, state };
}

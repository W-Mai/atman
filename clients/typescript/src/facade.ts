import { FlowApprovals } from "./approvals.ts";
import { defineMethod, HttpClient } from "./client.ts";
import type { FlowEventSubscription, RequestOptions, RpcMethod } from "./client.ts";
import { canonicalUuid, durableCursor, flowSource, journalCursor } from "./cursor.ts";
import type { DurableCursor, FlowSource } from "./cursor.ts";
import { ClientError } from "./errors.ts";
import { decodeDto, methods } from "./generated.ts";
import type { Dtos } from "./generated.ts";
import type { JsonValue } from "./schema.ts";

export interface SessionResult<Result> {
  readonly session_id: string;
  readonly result: Result;
}

export interface FlowResult<Result> {
  readonly flow: Readonly<FlowSource>;
  readonly result: Result;
}

type Submit = Pick<Dtos["SubmitFlowRequest"], "request_id" | "expected_head" | "user" | "invocation">;
type Control = Pick<Dtos["ControlFlowRequest"], "request_id" | "expected_revision" | "action" | "pause_key">;
type Output = Pick<Dtos["ReadFlowOutputRequest"], "after" | "limit">;
type Detail = Pick<Dtos["ReadFlowOutputDetailRequest"], "publication_id"> & { readonly expected_receipt?: DurableCursor | null };
type Events = Pick<Dtos["ReadFlowEventsRequest"], "limit"> & { readonly after?: DurableCursor | null };
type Conversation = Pick<Dtos["ReadConversationRequest"], "before" | "limit" | "include_source_parts" | "include_work_diffs" | "include_work_logs" | "include_tool_input" | "inherited_logs_after">;
type HistoryBranches = Omit<Dtos["HistoryBranchesRequest"], "flow" | "offset" | "limit"> &
  Partial<Pick<Dtos["HistoryBranchesRequest"], "offset" | "limit">>;
type HistoryReview = Omit<Dtos["HistoryReviewRequest"], "flow">;
type HistoryRevert = Readonly<{ request_id: string; branch: string }>;
type UserCutoff = Extract<Dtos["ConversationCutoff"], { kind: "before_user_turn" }>;
type CompletionCutoff = Extract<Dtos["ConversationCutoff"], { kind: "after_completed_turn" }>;
type HistoryItemSource = Readonly<{
  head: Dtos["HistoryHead"];
  observed: Dtos["HistorySource"];
  cutoff: UserCutoff;
  completed: CompletionCutoff | undefined;
}>;
type Drafts = Pick<Dtos["ReadFlowDraftsRequest"], "head" | "known">;
type Preview = Pick<Dtos["ReadFlowPreviewRequest"], "known">;
type InteractionOperation = Omit<Dtos["FlowInteractionOperation"], "flow">;
type QuestionKeys = Omit<Dtos["QuestionIdentity"], "source">;
type StartQuestion = QuestionKeys & Omit<Dtos["StartQuestionRequest"], "identity">;
type QuestionStatus = QuestionKeys & Omit<Dtos["QuestionStatusRequest"], "identity">;
type QuestionTranscript = QuestionKeys & Omit<Dtos["ReadQuestionTranscriptRequest"], "identity">;
type QuestionImage = QuestionKeys & Omit<Dtos["QuestionImageLocator"], "question"> & Omit<Dtos["QuestionTarget"], "identity">;
type QuestionObservation = QuestionTranscript & Pick<Dtos["ReadQuestionObservationRequest"], "known">;
type QuestionTarget = QuestionKeys & Omit<Dtos["QuestionTarget"], "identity">;
type QuestionFollowup = QuestionTarget & Omit<Dtos["QuestionFollowupRequest"], "question">;
type QuestionFollowupStatus = QuestionTarget & Omit<Dtos["QuestionFollowupStatusRequest"], "question">;
type QuestionExecution = QuestionTarget & Omit<Dtos["QuestionExecutionRequest"], "question">;
type QuestionStop = QuestionTarget & Omit<Dtos["QuestionStopRequest"], "question">;
type QuestionDiscard = QuestionTarget & Omit<Dtos["QuestionDiscardRequest"], "question">;
type QuestionDiscardStatus = QuestionTarget & Omit<Dtos["QuestionDiscardStatusRequest"], "question">;
type QuestionRefresh = QuestionTarget & Omit<Dtos["QuestionRefreshRequest"], "question">;
type QuestionRefreshStatus = QuestionTarget & Omit<Dtos["QuestionRefreshStatusRequest"], "question">;
type QuestionKeep = QuestionTarget & Omit<Dtos["QuestionKeepRequest"], "question">;
type QuestionKeepStatus = QuestionTarget & Omit<Dtos["QuestionKeepStatusRequest"], "question">;
type QuestionKeepInstalled = QuestionTarget & Omit<Dtos["QuestionKeepInstalledRequest"], "question">;
type QuestionModelCheck = QuestionTarget & Omit<Dtos["QuestionModelCheckRequest"], "question">;
type QuestionModelOptions = Omit<Dtos["QuestionModelOptionsRequest"], "question" | "flow"> & { question?: QuestionTarget };
type QuestionPromptSuggestion = QuestionTarget & Omit<Dtos["QuestionPromptSuggestionRequest"], "question">;

function source(condition: boolean, message: string): asserts condition {
  if (!condition) throw new ClientError("source", message);
}

function sameId(expected: string, actual: string): boolean {
  return canonicalUuid(expected) === canonicalUuid(actual);
}

function sameFlow(expected: FlowSource, actual: FlowSource): void {
  source(sameId(expected.session_id, actual.session_id) && sameId(expected.instance_id, actual.instance_id),
    "Flow reply differs from its original target");
}

function sameReceipt(expected: DurableCursor, actual: DurableCursor): void {
  source(sameId(expected.journal_id, actual.journal_id) && expected.sequence === actual.sequence && expected.digest === actual.digest,
    "Reply receipt differs from its original boundary");
}

function checkedTurn(expected: FlowSource, actual: Dtos["InputTurn"]): void {
  sameFlow(expected, actual.flow);
  canonicalUuid(actual.turn);
  canonicalUuid(actual.run);
}

function sameTurn(expected: Dtos["InputTurn"], actual: Dtos["InputTurn"]): boolean {
  return sameId(expected.turn, actual.turn) && sameId(expected.run, actual.run) && expected.epoch === actual.epoch;
}

function pageLimit(value: number | undefined, maximum: number): number {
  const limit = value === undefined ? 20 : value;
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > maximum) {
    throw new ClientError("request", `Page limit must be between 1 and ${maximum}`, "not_sent");
  }
  return limit;
}

function checked<Parameters, Result>(
  method: RpcMethod<Parameters, Result>,
  validate: (parameters: Parameters) => void,
  validateResult: (parameters: Parameters, result: Result) => void,
): Readonly<RpcMethod<Parameters, Result>> {
  return defineMethod({
    ...method,
    validate(parameters) { method.validate?.(parameters); validate(parameters); },
    validateResult(parameters, result) { method.validateResult?.(parameters, result); validateResult(parameters, result); },
  });
}

function acceptance(flow: FlowSource, value: Dtos["FlowAcceptance"]): void {
  canonicalUuid(value.message_id);
  durableCursor(value.receipt, flow);
  if (value.disposition.state !== "pending") durableCursor(value.disposition.by, flow);
}

function sessionView(id: string, value: Dtos["SessionView"]): void {
  source(sameId(id, value.session_id), "Session reply differs from its original target");
  journalCursor(value.catalog, id);
  if (value.default_flow != null) canonicalUuid(value.default_flow);
}

const create = checked(methods["session.create"], (request) => { canonicalUuid(request.session_id); },
  (request, result) => sessionView(request.session_id, result));
const open = checked(methods["session.open"], (request) => { canonicalUuid(request.session_id); },
  (request, result) => sessionView(request.session_id, result));
const editSession = checked(methods["session.edit"], request => {
  journalCursor(request.expected_catalog, request.session_id);
}, (request, response) => {
  if (response.kind === "deleted") {
    source(request.change.kind === "delete" && sameId(request.session_id, response.session_id),
      "Session deletion receipt differs from the reviewed Session");
    sameReceipt(request.expected_catalog, response.reviewed);
  } else {
    source(request.change.kind !== "delete", "Missing Session deletion receipt");
    sessionView(request.session_id, response.view);
    source(response.view.catalog.sequence >= request.expected_catalog.sequence, "Session edit returned an older catalog");
  }
});
const selectDefaultFlow = checked(methods["session.select_flow"], request => { flowSource(request.flow); },
  ({ flow }, result) => {
    sessionView(flow.session_id, result);
    source(result.default_flow != null && sameId(flow.instance_id, result.default_flow),
      "Default Flow reply differs from the selected Flow");
  });
const projectRevision = /^[0-9a-f]{64}$/;
const projects = checked(methods["project.list"], (request) => {
  pageLimit(request.limit ?? 50, 50);
  if (request.after != null) {
    source(projectRevision.test(request.after.revision) && request.after.offset > 0,
      "Project cursor has no valid directory boundary");
  }
}, (request, result) => {
  const offset = request.after?.offset ?? 0;
  source(projectRevision.test(result.revision) &&
    (request.after == null || request.after.revision === result.revision),
    "Project page differs from its original directory revision");
  source(result.projects.length <= pageLimit(request.limit ?? 50, 50), "Project page exceeds its requested limit");
  if (result.after != null) {
    source(result.projects.length > 0 && result.after.revision === result.revision &&
      result.after.offset === offset + result.projects.length, "Project page has an unrelated continuation");
  }
});
const projectDirectory = checked(methods["project.directory"], (request) => {
  pageLimit(request.limit ?? 50, 50);
  if (request.after != null) {
    source(!request.refresh && projectRevision.test(request.after.revision) && request.after.offset > 0,
      "Project directory cursor has no valid query boundary");
  }
}, (request, result) => {
  if (result.state === "changed") {
    source(request.after != null, "Project directory invalidated an unrelated continuation");
    return;
  }
  if (result.state === "unknown_project") {
    source(request.target.kind === "sessions", "Project directory is missing a requested Project");
    return;
  }
  const { page } = result;
  const { rows } = page;
  source(rows.kind === request.target.kind && page.sort === (request.sort ?? "newest_first") &&
    projectRevision.test(page.revision) && projectRevision.test(page.catalog_revision) &&
    (request.after == null || page.revision === request.after.revision), "Project directory page differs from its original query");
  const count = rows.kind === "sessions" ? rows.sessions.length : rows.projects.length;
  const next = (request.after?.offset ?? 0) + count;
  source(count <= pageLimit(request.limit ?? 50, 50) && next <= page.total && (page.after == null
    ? next === page.total : count > 0 && next < page.total && page.after.offset === next && page.after.revision === page.revision),
  "Project directory page has an unrelated continuation");
  if (rows.kind === "sessions") {
    source(request.target.kind === "sessions" && (rows.project_root ?? null) === (request.target.project_root ?? null),
      "Project Session page differs from its original Project");
    distinctDirectorySessions(rows.sessions);
    return;
  }
  const roots = new Set<string | null>();
  for (const group of rows.projects) {
    const root = group.project_root ?? null;
    source(!roots.has(root) && (group.record == null || group.record.project_root === root) &&
      group.preview.length === Math.min(5, group.session_count), "Project directory group has an unrelated preview");
    roots.add(root);
    distinctDirectorySessions(group.preview);
  }
});

function distinctDirectorySessions(rows: readonly Dtos["ProjectSessionEntry"][]): void {
  const ids = new Set(rows.map(({ kind, id }) => `${kind}/${canonicalUuid(id)}`));
  source(ids.size === rows.length, "Project directory page repeats a Session source");
}

const projectPin = checked(methods["project.set_pinned"], (request) => {
  source(/^[0-9a-f]{16}$/.test(request.fingerprint) && projectRevision.test(request.expected_revision),
    "Project Pin requires an observed Project and directory revision");
}, (request, result) => {
  source(projectRevision.test(result.revision) && result.project.fingerprint === request.fingerprint &&
    result.project.pinned === request.pinned, "Project Pin receipt differs from the requested state");
});
const projectEdit = checked(methods["project.edit"], (request) => {
  source(/^[0-9a-f]{16}$/.test(request.fingerprint) && projectRevision.test(request.expected_revision),
    "Project edit requires an observed Project and directory revision");
}, (request, result) => {
  source(projectRevision.test(result.revision) && result.fingerprint === request.fingerprint, "Project edit receipt names another Project");
  if (request.change.kind === "delete") source(result.project == null, "A deleted Project is still listed");
  else source(result.project != null && result.project.fingerprint === request.fingerprint && result.project.archived === request.change.archived,
    "Project edit receipt differs from the requested state");
});
const workspaceRootId = /^[a-z0-9_-]{1,48}$/i;
const workspaceEncoder = new TextEncoder();

function workspaceComponent(name: string): boolean {
  return workspaceEncoder.encode(name).byteLength <= 255 &&
    name.length > 0 && name !== "~" && !name.startsWith(".") && !/[ .]$/.test(name) &&
    !/[\p{Cc}/\\:<>"|?*]/u.test(name);
}

const workspaceRoots = checked(methods["project.workspaceRoots"], () => {}, (_, result) => {
  if (result.state !== "ready") return;
  const roots = result.directory.roots;
  source(roots.length <= 16 && new Set(roots.map(root => root.id)).size === roots.length &&
    roots.every(root => workspaceRootId.test(root.id) && root.label.trim().length > 0 &&
      workspaceEncoder.encode(root.label).byteLength <= 128 && !/\p{Cc}/u.test(root.label)),
  "Invalid workspace roots directory");
});

const workspaceFolders = checked(methods["project.workspaceFolders"], (request) => {
  source(workspaceRootId.test(request.root_id) && request.components.length <= 32 &&
    request.components.every(workspaceComponent) &&
    workspaceEncoder.encode(request.components.join("/") + "/").byteLength <= 4096,
  "Invalid workspace root or folder components");
  pageLimit(request.limit ?? 50, 50);
  if (request.after != null) canonicalUuid(request.after);
}, (request, result) => {
  if (result.state !== "ready") return;
  const { page } = result;
  source(page.root_id === request.root_id && page.components.length === request.components.length &&
    page.components.every((component, index) => component === request.components[index]),
  "Workspace page belongs to another directory");
  source(page.folders.length <= (request.limit ?? 50) && page.folders.every(workspaceComponent) &&
    new Set(page.folders).size === page.folders.length, "Invalid workspace folder listing");
  canonicalUuid(page.selection);
  if (page.after != null) {
    canonicalUuid(page.after);
    source(page.folders.length === (request.limit ?? 50) && page.after !== page.selection && page.after !== request.after,
      "Invalid workspace continuation");
  }
});

function workspaceOpenResponse(operation: string, response: Dtos["WorkspaceOpenResponse"]): void {
  source(sameId(operation, response.operation_id), "Workspace reply belongs to another operation");
  const progress = response.progress;
  if (progress.state === "unseen" || progress.state === "prepared") return;
  source(/^[0-9a-f]{16}$/.test(progress.fingerprint), "Workspace reply has an invalid Project identity");
  if (progress.state === "session_created") journalCursor(progress.catalog, progress.session_id);
  if (progress.state === "conversation_ready") {
    const flow = flowSource(progress.flow);
    source(sameId(flow.session_id, flow.instance_id) && response.failure == null,
      "Workspace reply has no canonical Conversation");
    journalCursor(progress.catalog, flow.session_id);
    durableCursor(progress.receipt, flow);
  }
}

const workspaceOpen = checked(methods["project.openWorkspace"], (request) => {
  source(!sameId(request.operation_id, request.selection), "Workspace open requires independent operation and selection identities");
}, (request, response) => workspaceOpenResponse(request.operation_id, response));

const workspaceOpenStatus = checked(methods["project.workspaceOpenStatus"], (request) => {
  canonicalUuid(request.operation_id);
}, (request, response) => workspaceOpenResponse(request.operation_id, response));

const gitCoAuthorSet = checked(methods["settings.git_co_author.set"], () => {}, (request, result) => {
  source(result.enabled === request.enabled, "Commit co-author receipt differs from the requested value");
});
const promptSuggestionSet = checked(methods["settings.prompt_suggestion.set"], () => {}, (request, result) => {
  source(result.enabled === request.enabled, "Prompt suggestion setting receipt differs from the requested value");
});
const flows = checked(methods["session.flows"], (request) => {
  canonicalUuid(request.session_id);
  pageLimit(request.limit, 50);
  if (request.before != null) canonicalUuid(request.before);
}, (request, result) => {
  journalCursor(result.catalog, request.session_id);
  source(result.instances.length <= pageLimit(request.limit, 50), "Flow page exceeds its requested limit");
  for (const row of result.instances) {
    source(sameId(request.session_id, row.flow.session_id), "Flow catalog row belongs to another Session");
    flowSource(row.flow);
  }
  if (result.next != null) canonicalUuid(result.next);
});
const bootstrap = checked(methods["session.bootstrap"], (request) => {
  canonicalUuid(request.session_id);
  journalCursor(request.expected_catalog, request.session_id);
}, (request, result) => {
  sameFlow({ session_id: request.session_id, instance_id: request.session_id }, result.flow);
  durableCursor(result.receipt, result.flow);
  if (result.acceptance != null) acceptance(result.flow, result.acceptance);
});
function submission(method: typeof methods["flow.submit"] | typeof methods["flow.nudge"] | typeof methods["flow.course_correct"] | typeof methods["flow.redirect"]) {
  return checked(method, (request) => {
    flowSource(request.flow);
    canonicalUuid(request.request_id);
    if (request.expected_head != null) canonicalUuid(request.expected_head.branch);
  }, (request, result) => {
    sameFlow(request.flow, result.flow);
    source(sameId(request.request_id, result.request_id), "Submission reply belongs to another request");
    acceptance(request.flow, result.acceptance);
  });
}
const submit = submission(methods["flow.submit"]);
const nudge = submission(methods["flow.nudge"]);
const courseCorrect = submission(methods["flow.course_correct"]);
const redirect = submission(methods["flow.redirect"]);
const inputStatus = checked(methods["flow.input_status"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(sameId(request.request_id, result.request_id), "Input status belongs to another request");
  const value = result.observation;
  if (value == null) return;
  canonicalUuid(value.message_id);
  durableCursor(value.accepted, request.flow);
  durableCursor(value.observed_receipt, request.flow);
  if (value.input.state !== "pending") durableCursor(value.input.receipt, request.flow);
  if (value.input.state === "committed") {
    checkedTurn(request.flow, value.input.lease);
  }
});
const control = checked(methods["flow.control"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
  if (request.action === "release_pause") {
    source(request.pause_key != null, "Release pause requires its original pause identity");
    canonicalUuid(request.pause_key);
  } else source(request.pause_key == null, "A pause identity only applies to release_pause");
}, (request, result) => {
  source(sameId(request.request_id, result.request_id), "Control reply belongs to another request");
  durableCursor(result.receipt, request.flow);
});
const overview = checked(methods["flow.overview"], (request) => {
  flowSource(request.flow);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  durableCursor(result.cursor, request.flow);
});
const overviewResources = checked(methods["flow.overview_resources"], request => { flowSource(request.flow); },
  (request, result) => { sameFlow(request.flow, result.flow); });
const workspace = checked(methods["flow.workspace"], request => { flowSource(request.flow); },
  (request, result) => {
    sameFlow(request.flow, result.flow);
    if (result.workspace?.sponsor != null) flowSource(result.workspace.sponsor);
  });
const execution = checked(methods["flow.execution"], (request) => {
  flowSource(request.flow);
  if (request.request_id != null) canonicalUuid(request.request_id);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  const observed = durableCursor(result.cursor, request.flow);
  if (result.pause_keys != null) {
    const keys = new Set(result.pause_keys.map(canonicalUuid));
    source(keys.size === result.pause_keys.length && result.paused === (keys.size > 0),
      "Execution status contains invalid pause identities");
  }
  source(request.request_id == null ? result.request_id == null :
    result.request_id != null && sameId(request.request_id, result.request_id),
  "Execution status belongs to another control request");
  source(result.allowed_actions.length <= 1 && result.allowed_actions.every((action) =>
    action === "recover" ? result.phase === "interrupted" : action === "cancel_turn" && result.loaded &&
      ["running", "waiting", "finishing"].includes(result.phase)),
  "Execution status contains an unrelated action");
  if (result.control == null) return;
  source(request.request_id != null && (result.control.action === "cancel_turn" || result.control.action === "recover"),
    "Execution status contains an unrelated control receipt");
  const accepted = durableCursor(result.control.accepted, request.flow);
  source(accepted.sequence <= observed.sequence, "Control acceptance is ahead of the execution observation");
  if (accepted.sequence === observed.sequence) sameReceipt(accepted, observed);
  if (result.control.applied == null) return;
  const applied = durableCursor(result.control.applied, request.flow);
  source(accepted.sequence <= applied.sequence && applied.sequence <= observed.sequence,
    "Control completion is outside the execution observation");
  if (accepted.sequence === applied.sequence) sameReceipt(accepted, applied);
  if (applied.sequence === observed.sequence) sameReceipt(applied, observed);
});
const output = checked(methods["flow.output"], (request) => {
  flowSource(request.flow);
  pageLimit(request.limit, 50);
  if (request.after != null) canonicalUuid(request.after);
}, (request, result) => {
  source(result.messages.length <= pageLimit(request.limit, 50), "Output page exceeds its requested limit");
  if (result.next != null) canonicalUuid(result.next);
  source(!result.has_more || result.next != null, "Output page has no continuation boundary");
});
const detail = checked(methods["flow.output_detail"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.publication_id);
  if (request.expected_receipt != null) durableCursor(request.expected_receipt, request.flow);
}, (request, result) => {
  source(sameId(request.publication_id, result.publication_id), "Output detail belongs to another publication");
  durableCursor(result.receipt, request.flow);
  if (request.expected_receipt != null) sameReceipt(request.expected_receipt, result.receipt);
  source(result.has_artifact === (result.artifacts.length > 0), "Artifact flag differs from its identities");
  const ids = new Set<string>();
  for (const artifact of result.artifacts) {
    source(artifact.id.trim().length > 0 && !ids.has(artifact.id), "Artifact identity is empty or duplicated");
    source(/^[0-9a-f]{64}$/i.test(artifact.digest), "Artifact digest is invalid");
    ids.add(artifact.id);
  }
});
const events = checked(methods["flow.events"], (request) => {
  flowSource(request.flow);
  pageLimit(request.limit, 128);
  if (request.after != null) durableCursor(request.after, request.flow);
}, (request, result) => {
  source(result.batches.length <= pageLimit(request.limit, 128), "Event page exceeds its requested limit");
  for (const batch of result.batches) durableCursor(batch.receipt, request.flow);
  if (result.next != null) durableCursor(result.next, request.flow);
  source(!result.has_more || result.next != null, "Event page has no continuation boundary");
  const last = result.batches.at(-1)?.receipt ?? request.after;
  if (last != null) {
    source(result.next != null, "Event page lost its captured boundary");
    sameReceipt(last, result.next);
  } else source(result.next == null, "Empty event page has an unrelated boundary");
});
const eventStream = {
  ...methods["flow.events"],
  decodeBatch: (value: unknown) => decodeDto("FlowEventBatch", value),
};
function receiptEvent(batch: Dtos["FlowEventBatch"]): Dtos["FlowEventBatch"] {
  source(batch.facts.length === 0, "Device event contains private Flow facts");
  return batch;
}
const receiptEvents = defineMethod({
  ...events,
  validateResult(request, result) {
    events.validateResult?.(request, result);
    result.batches.forEach(receiptEvent);
  },
});
const receiptStream = {
  ...eventStream,
  decodeBatch: (value: unknown) => receiptEvent(eventStream.decodeBatch(value)),
};

function conversationItemKey(id: Dtos["ConversationItemId"]): string {
  return [id.commit, id.fact, id.item, id.message].join(":");
}

function conversationBoundary(flow: FlowSource, before: Pick<Dtos["ConversationBefore"], "source" | "head">): void {
  sameFlow(flow, before.source.flow);
  durableCursor(before.source.cursor, flow);
  canonicalUuid(before.source.branch);
  source(sameId(before.source.branch, before.head.branch), "Conversation continuation has an unrelated head");
}

function executionRecordKey(record: Dtos["ConversationDiffRecord"]): string {
  return [record.commit, record.fact, record.item].join(":");
}

function executionRecord(boundary: Dtos["HistorySource"], receipt: DurableCursor, record: Dtos["ConversationDiffRecord"]): void {
  durableCursor(receipt, boundary.flow);
  withinHistory(receipt, boundary.cursor);
  source(receipt.sequence === record.commit && record.commit > 0, "Receipt differs from its execution record");
}

function validLogHandle(handle: string, session: string): boolean {
  const prefix = `bg_${session}_`;
  return handle.startsWith(prefix) && /^(0|[1-9]\d*)$/.test(handle.slice(prefix.length));
}

function inheritedLogCursor(flow: FlowSource, cursor: Dtos["ConversationInheritedLogCursor"]): void {
  durableCursor(cursor.activation, flow);
  ordinal(cursor.offset);
  source(cursor.offset > 0 && cursor.offset % 64 === 0 &&
    /^[a-f0-9]{64}$/.test(cursor.publication_digest), "Invalid inherited log continuation");
}

const conversation = checked(methods["flow.conversation"], (request) => {
  flowSource(request.flow);
  pageLimit(request.limit, 32);
  if (request.before != null) conversationBoundary(request.flow, request.before);
  if (request.inherited_logs_after != null) {
    source(request.include_work_logs === true && request.before == null,
      "Inherited log continuation requires a directory-only read");
    inheritedLogCursor(request.flow, request.inherited_logs_after);
  }
}, (request, response) => {
  if (response.state === "capacity") {
    sameFlow(request.flow, response.flow);
    return;
  }
  const { page } = response;
  sameFlow(request.flow, page.flow);
  sameFlow(request.flow, page.source.flow);
  durableCursor(page.source.cursor, request.flow);
  source(sameId(page.source.branch, page.head.branch), "Conversation page has an unrelated head");
  source(page.items.length <= pageLimit(request.limit, 32), "Conversation page exceeds its requested limit");
  if (request.before != null) {
    const expected = request.before;
    sameReceipt(expected.source.cursor, page.source.cursor);
    source(sameId(expected.head.branch, page.head.branch) && expected.head.version === page.head.version,
      "Conversation page changed its original history head");
  }
  if (page.before != null) {
    conversationBoundary(request.flow, page.before);
    sameReceipt(page.source.cursor, page.before.source.cursor);
    source(sameId(page.head.branch, page.before.head.branch) && page.head.version === page.before.head.version,
      "Conversation continuation changed its original history head");
    const first = page.items[0];
    source(first !== undefined && conversationItemKey(first.id) === conversationItemKey(page.before.item),
      "Conversation continuation does not match the oldest row");
  }
  for (const item of page.items) {
    if (item.imported_from != null) {
      const original = item.imported_from;
      flowSource(original.flow);
      durableCursor(original.receipt, original.flow);
      source(!sameId(page.flow.instance_id, original.flow.instance_id) &&
        original.record.commit === original.receipt.sequence, "Fork row has invalid original provenance");
      ordinal(original.record.fact);
      ordinal(original.record.item);
      source(item.work == null && item.user_turn == null && item.completed_turn == null &&
        (item.body.kind !== "message" || !item.body.parts.some(part => part.kind === "tool_call" && part.approval_key != null)),
        "Fork row carries active conversation authority");
    }
    if (item.source_parts != null) {
      source(item.body.kind === "message" && item.source_parts.length === item.body.parts.length,
        "Conversation ordinals do not match the projected parts");
    }
    if (item.work != null) {
      checkedTurn(request.flow, item.work.lease);
      if (item.work.publication != null) canonicalUuid(item.work.publication);
    }
    if (item.user_turn != null) {
      const cutoff = item.user_turn;
      source(cutoff.kind === "before_user_turn" && cutoff.receipt.sequence === item.id.commit,
        "User cutoff differs from its original journal record");
      canonicalUuid(cutoff.input);
      historyLease(request.flow, cutoff.lease);
      durableCursor(cutoff.receipt, request.flow);
      withinHistory(cutoff.receipt, page.source.cursor);
      if (item.body.kind === "message") {
        source(item.body.role === "user" && sameId(item.body.turn, cutoff.lease.turn),
          "User cutoff differs from its displayed authored message");
      }
      if (item.work != null) sameLease(cutoff.lease, item.work.lease);
    }
    if (item.completed_turn != null) {
      const cutoff = item.completed_turn;
      source(item.user_turn != null && cutoff.kind === "after_completed_turn" &&
        cutoff.receipt.sequence > item.id.commit, "Completion is outside its authored turn");
      sameLease(item.user_turn.lease, cutoff.lease);
      forkCutoff(request.flow, cutoff, page.source.cursor);
    }
  }
  if (page.work_diffs != null) {
    source(request.include_work_diffs === true, "Unexpected Work diff index");
    const seen = new Set<string>();
    for (const entry of page.work_diffs.entries) {
      executionRecord(page.source, entry.receipt, entry.record);
      checkedTurn(request.flow, entry.lease);
      source(page.items.some(item => item.work && sameTurn(item.work.lease, entry.lease)), "Diff belongs to another Work turn");
      const key = executionRecordKey(entry.record);
      source(!seen.has(key), "Repeated Work diff record");
      seen.add(key);
    }
  }
  if (page.work_logs != null) {
    source(request.include_work_logs === true, "Unexpected Work log index");
    const seen = new Set<string>();
    for (const entry of page.work_logs.entries) {
      executionRecord(page.source, entry.receipt, entry.record);
      checkedTurn(request.flow, entry.lease);
      source(page.items.some(item => item.work && sameTurn(item.work.lease, entry.lease)), "Log belongs to another Work turn");
      const validExtent = entry.bytes == null ? entry.drained == null :
        Number.isSafeInteger(entry.bytes) && entry.bytes >= 0 && entry.drained != null;
      source(validLogHandle(entry.handle, request.flow.session_id) &&
        validExtent && !seen.has(entry.handle), "Invalid or repeated Work log");
      seen.add(entry.handle);
    }
  }
  const after = request.inherited_logs_after;
  const logs = page.inherited_logs;
  if (after != null) {
    source(logs != null && page.items.length === 0 && page.before == null &&
      page.work_diffs == null && page.work_logs == null,
      "Inherited log continuation returned another conversation projection");
  }
  if (logs != null) {
    source(request.include_work_logs === true, "Unexpected inherited log index");
    const activation = after?.activation ?? logs.entries[0]?.receipt;
    source(activation !== undefined && logs.entries.length > 0, "Inherited log page is empty");
    const start = after?.offset ?? 0;
    if (logs.publication_digest != null) {
      source(/^[a-f0-9]{64}$/.test(logs.publication_digest), "Invalid Fork publication digest");
    }
    if (after != null) {
      source(logs.publication_digest === after.publication_digest,
        "Inherited log page belongs to a different publication");
    }
    const seen = new Set<string>();
    for (const [index, entry] of logs.entries.entries()) {
      executionRecord(page.source, entry.receipt, entry.record);
      sameReceipt(activation, entry.receipt);
      flowSource(entry.original);
      ordinal(entry.bytes);
      ordinal(entry.record.item);
      source(entry.record.fact === 0xffffffff && entry.record.item === start + index &&
        !sameId(entry.original.session_id, request.flow.session_id) &&
        validLogHandle(entry.handle, entry.original.session_id) && !seen.has(entry.handle),
        "Invalid or repeated inherited log");
      seen.add(entry.handle);
    }
    if (logs.next != null) {
      inheritedLogCursor(request.flow, logs.next);
      sameReceipt(activation, logs.next.activation);
      source(logs.truncated && logs.next.offset === start + logs.entries.length &&
        logs.next.publication_digest === logs.publication_digest,
        "Inherited log continuation changed its publication or position");
    } else if (after != null || logs.publication_digest != null) {
      source(!logs.truncated, "Inherited log continuation was omitted");
    }
  }
});

const conversationDiff = checked(methods["flow.conversation_diff"], ({ locator }) => {
  conversationBoundary(locator.source.flow, locator);
  executionRecord(locator.source, locator.receipt, locator.record);
}, ({ locator, offset, limit }, result) => {
  if (result.state !== "ready") return;
  const actual = result.locator;
  conversationBoundary(locator.source.flow, actual);
  sameReceipt(locator.source.cursor, actual.source.cursor);
  sameHead(locator.head, actual.head);
  sameReceipt(locator.receipt, actual.receipt);
  source(executionRecordKey(locator.record) === executionRecordKey(actual.record), "Diff reply belongs to another event");
  source(result.offset === offset && result.next_offset === offset + result.lines.length &&
    result.lines.length <= limit && result.next_offset <= result.total_lines &&
    (result.next_offset === result.total_lines || result.lines.length > 0), "Invalid diff line window");
});

const conversationLog = checked(methods["flow.conversation_log"], ({ locator, verification }) => {
  conversationBoundary(locator.source.flow, locator);
  historyHead(locator.head);
  executionRecord(locator.source, locator.receipt, locator.record);
  canonicalUuid(verification.id);
}, ({ locator, offset, limit, verification }, result) => {
  source((result.state === "verification_cancelled") === (verification.cancel === true),
    "Log cancellation does not match the request");
  if (result.state !== "ready" && result.state !== "verifying") return;
  const actual = result.locator;
  conversationBoundary(locator.source.flow, actual);
  sameReceipt(locator.source.cursor, actual.source.cursor);
  sameHead(locator.head, actual.head);
  sameReceipt(locator.receipt, actual.receipt);
  source(executionRecordKey(locator.record) === executionRecordKey(actual.record), "Log reply belongs to another checkpoint");
  if (result.state === "verifying") {
    source(result.verified_bytes > 0 && result.verified_bytes < result.total_bytes, "Invalid log verification progress");
    return;
  }
  const bytes = result.next_offset - offset;
  const encoded = new TextEncoder().encode(result.content).byteLength;
  source(result.offset === offset && bytes >= 0 && bytes <= limit && encoded >= bytes && encoded <= bytes * 3 &&
    result.next_offset <= result.total_bytes && result.has_more === (result.next_offset < result.total_bytes) &&
    (!result.has_more || bytes > 0), "Invalid log byte window");
});

function workLocator(locator: Dtos["ConversationUsageLocator"]): void {
  conversationBoundary(locator.source.flow, locator);
  historyHead(locator.head);
  historyLease(locator.source.flow, locator.lease);
  const { item } = locator;
  source(item.commit > 0 && item.commit <= locator.source.cursor.sequence && item.item === 0,
    "Work details require a row in the observed conversation");
}

function sameWorkLocator(locator: Dtos["ConversationUsageLocator"], actual: Dtos["ConversationUsageLocator"]): void {
  conversationBoundary(locator.source.flow, actual);
  sameReceipt(locator.source.cursor, actual.source.cursor);
  sameHead(locator.head, actual.head);
  sameLease(locator.lease, actual.lease);
  source(conversationItemKey(locator.item) === conversationItemKey(actual.item), "Work detail belongs to another conversation row");
}

const conversationWorkflow = checked(methods["flow.conversation_workflow"], ({ locator, offset, expanded_groups }) => {
  workLocator(locator);
  ordinal(offset);
  source(expanded_groups.length <= 64, "Too many expanded workflow groups");
}, ({ locator, offset, compact, inspect, summary_only }, result) => {
  if (result.state !== "ready") return;
  sameWorkLocator(locator, result.locator);
  ordinal(result.total);
  if (summary_only) source(result.supports_summary_only === true && result.total === 0 && !result.inspector && !result.last_tool, "Unexpected outline in a workflow heading");
  source(!result.inspector || result.inspector.node.id === inspect, "Workflow inspector belongs to another node");
  source(result.offset === offset && result.rows.length === Math.max(0, Math.min(compact ? 19 : 96, result.total - offset)),
    "Invalid workflow row window");
});

const conversationUsage = checked(methods["flow.conversation_usage"], ({ locator }) => workLocator(locator), ({ locator }, result) => {
  if (result.state !== "ready") return;
  sameWorkLocator(locator, result.locator);
  const routes = new Set<string>();
  for (const row of result.routes) {
    const key = JSON.stringify([row.provider, row.model, row.purpose, row.scope, row.source]);
    source(!routes.has(key) && row.calls > 0 && row.failures <= row.calls &&
      row.cache_read_calls <= row.calls && (row.cache_read_calls > 0) === (row.cache_read > 0) &&
      row.cache_read + row.cache_write <= row.input,
      "Usage reply contains an invalid route total");
    routes.add(key);
  }
});

function conversationPart(locator: Dtos["ConversationMessageLocator"]): void {
  conversationBoundary(locator.source.flow, locator);
  source(locator.item.commit > 0 && locator.item.commit <= locator.source.cursor.sequence,
    "Part record is outside its observed conversation");
}

function sameConversationPart(
  expected: Dtos["ConversationImageLocator"],
  actual: Dtos["ConversationImageLocator"],
): void {
  conversationBoundary(expected.source.flow, actual);
  sameReceipt(expected.source.cursor, actual.source.cursor);
  sameHead(expected.head, actual.head);
  source(conversationItemKey(expected.item) === conversationItemKey(actual.item) && expected.part === actual.part,
    "Part reply differs from its original conversation record");
}

function validateMessagePosition({locator, position}: Dtos["ReadConversationMessageRequest"]) {
  conversationPart(locator);
  ordinal(position.part);
  ordinal(position.offset);
}

function validateMessagePage(
  {locator, position, seek}: Dtos["ReadConversationMessageRequest"] & {seek?: Dtos["ConversationTextSeek"] | null},
  result: Dtos["ReadConversationMessageResponse"],
) {
  if (result.state !== "ready") return;
  const actual = result.locator;
  sameFlow(locator.source.flow, actual.source.flow);
  sameReceipt(locator.source.cursor, actual.source.cursor);
  sameHead(locator.head, actual.head);
  source(sameId(locator.source.branch, actual.source.branch) && conversationItemKey(locator.item) === conversationItemKey(actual.item)
    && result.position.part === position.part && result.position.offset === position.offset, "Message page belongs to another source");
  const extent = result.extent;
  source(seek == null || extent != null, "Message seek omitted its window extent");
  if (extent == null) {
    checkMessageTextPage(position, result);
    return;
  }
  ordinal(extent.start);
  ordinal(extent.bytes);
  const {start, bytes} = extent;
  const length = checkMessageTextPage({part: position.part, offset: start}, result);
  source(length <= bytes - start && (result.next?.part === position.part) === (start + length < bytes),
    "Message window falls outside its authorized part");
  if (seek === "end") {
    const tail = Math.max(0, bytes - 8192);
    source(start >= tail && start <= (tail === 0 ? 0 : tail + 3) && start + length === bytes,
      "Message tail belongs to another window");
  } else if (seek === "byte") {
    source((bytes === 0 ? position.offset === 0 : position.offset < bytes) &&
      start <= position.offset && position.offset - start <= 3 && (bytes === 0 || position.offset < start + length),
    "Message seek differs from the requested byte");
  } else {
    source(start === position.offset, "Message window differs from the requested offset");
  }
}

const conversationMessage = checked(methods["flow.conversation_message"], validateMessagePosition, validateMessagePage);
const recordedMessage = checked(methods["flow.recorded_message"], (request: Dtos["ReadRecordedMessageRequest"]) => {
  validateMessagePosition(request);
  source(request.seek !== "end" || request.position.offset === 0, "End seek requires byte offset zero");
},
  (request: Dtos["ReadRecordedMessageRequest"], result) => {
    validateMessagePage(request, result);
    if (request.tool_only && result.state === "ready") source(result.kind === "tool_output" &&
      (result.next == null || result.next.part === request.position.part), "Recorded output left its tool result");
  });

function checkMessageTextPage(position: Dtos["ConversationTextPosition"], result: {text: string; next?: Dtos["ConversationTextPosition"] | null}) {
  const length = new TextEncoder().encode(result.text).length;
  source(length <= 8192, "Message page exceeds its byte limit");
  if (result.next) source((result.next.part === position.part && length > 0 && result.next.offset === position.offset + length)
    || (result.next.part === position.part + 1 && result.next.offset === 0), "Invalid message continuation");
  return length;
}

const conversationImage = checked(methods["flow.conversation_image"], ({ locator }) => conversationPart(locator),
  ({ locator }, result) => {
    if (result.state === "ready") sameConversationPart(locator, result.locator);
  });

const conversationArtifact = checked(methods["flow.conversation_artifact"], ({ locator, verification }) => {
  conversationPart(locator);
  source(/^out_[0-9a-f]{32}$/i.test(locator.id), "Artifact identity is invalid");
  if (verification) canonicalUuid(verification.id);
}, ({ locator, offset, limit, verification }, result) => {
  if (result.state === "verification_cancelled") {
    source(verification?.cancel === true, "Unexpected artifact cancellation");
    return;
  }
  source(!verification?.cancel, "Artifact cancellation was not acknowledged");
  if (result.state !== "ready" && result.state !== "verifying") return;
  const actual = result.locator;
  sameConversationPart(locator, actual);
  source(locator.id === actual.id, "Artifact reply differs from its original result");
  if (result.state === "verifying") {
    source(verification != null && result.verified_bytes > 0 && result.verified_bytes < result.total_bytes,
      "Artifact reply has invalid verification progress");
    return;
  }
  const bytes = new TextEncoder().encode(result.content).byteLength;
  source(bytes <= limit && result.offset === offset && result.next_offset - offset === bytes &&
    result.next_offset <= result.total_bytes && result.has_more === (result.next_offset < result.total_bytes) &&
    (!result.has_more || bytes > 0), "Artifact reply has an invalid byte window");
});

const preview = checked(methods["flow.preview"], (request) => {
  flowSource(request.flow);
  if (request.known != null) {
    canonicalUuid(request.known.host_generation);
    canonicalUuid(request.known.worker_incarnation);
    ordinal(request.known.revision);
  }
}, (request, result) => {
  if (result.state === "unavailable") {
    sameFlow(request.flow, result.flow);
    return;
  }
  const edition = result.state === "ready" ? result.snapshot.edition : result.edition;
  canonicalUuid(edition.host_generation);
  canonicalUuid(edition.worker_incarnation);
  ordinal(edition.revision);
  const known = request.known;
  const sameOwner = known != null && sameId(known.host_generation, edition.host_generation) &&
    sameId(known.worker_incarnation, edition.worker_incarnation);
  if (result.state === "unchanged") {
    sameFlow(request.flow, result.flow);
    source(sameOwner && known.revision === edition.revision, "Preview wait differs from its requested edition");
    return;
  }
  const snapshot = result.snapshot;
  sameFlow(request.flow, snapshot.flow);
  source(!sameOwner || edition.revision !== known.revision, "Preview change reused its known edition");
  canonicalUuid(snapshot.head.branch);
  if (snapshot.active != null) checkedTurn(request.flow, snapshot.active);
  if (snapshot.completion != null) checkedTurn(request.flow, snapshot.completion.lease);
  const status = snapshot.session_status;
  if (status?.running != null) {
    source(status.activity === "waiting" || status.running === (status.activity === "running"),
      "Session preview has conflicting execution state");
  }
  if (status?.completion != null) {
    const lease = status.completion.lease;
    checkedTurn({ session_id: request.flow.session_id, instance_id: lease.flow.instance_id }, lease);
  }
  if (status?.finished_at_micros != null) source(Number.isSafeInteger(status.finished_at_micros),
    "Session preview completion time is outside the client range");
});

const drafts = checked(methods["flow.drafts"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.head.branch);
  if (request.known != null) {
    canonicalUuid(request.known.host_generation);
    canonicalUuid(request.known.worker_incarnation);
  }
}, (request, result) => {
  const matchesHead = (head: Dtos["HistoryHead"]) =>
    sameId(request.head.branch, head.branch) && request.head.version === head.version;
  if (result.state === "unchanged") {
    sameFlow(request.flow, result.flow);
    const known = request.known;
    source(known != null && matchesHead(result.head) &&
      sameId(known.host_generation, result.known.host_generation) &&
      sameId(known.worker_incarnation, result.known.worker_incarnation) && known.revision === result.known.revision,
    "Draft wait result differs from the requested edition");
    return;
  }
  if (result.state !== "ready") {
    sameFlow(request.flow, result.flow);
    if (result.state === "history_changed") source(!matchesHead(result.head), "Draft history did not change");
    return;
  }
  const { snapshot } = result;
  sameFlow(request.flow, snapshot.flow);
  source(matchesHead(snapshot.head), "Draft snapshot belongs to another history head");
  canonicalUuid(snapshot.host_generation);
  canonicalUuid(snapshot.worker_incarnation);
  const after = durableCursor(snapshot.after, request.flow);
  const checkPrefix = (value: DurableCursor) => {
    const position = durableCursor(value, request.flow);
    source(position.sequence <= after.sequence, "Draft receipt is ahead of its sampled journal");
    if (position.sequence === after.sequence) sameReceipt(position, after);
  };
  draftContent(request.flow, snapshot, checkPrefix);
});

type DraftContents<P> = Pick<Dtos["FlowDraftSnapshot"], "active" | "calls" | "final_answer"> & {
  work?: { lease: Dtos["InputTurn"]; admission?: P | null;
    latest_final?: { publication: string; receipt: P } | null } | null;
  handoffs: readonly { lease: Dtos["InputTurn"]; run: string; publication: string; receipt: P;
    item: Dtos["ConversationItemId"]; parts: readonly Dtos["FlowDraftHandoffPart"][] }[];
};

function draftContent<P extends { sequence: number }>(
  flow: FlowSource, snapshot: DraftContents<P>, checkPrefix: (value: P) => void,
): void {
  const active = snapshot.active;
  if (active != null) checkedTurn(flow, active);
  if (snapshot.work != null) {
    checkedTurn(flow, snapshot.work.lease);
    source(active != null && sameTurn(active, snapshot.work.lease), "Draft Work belongs to an inactive turn");
    if (snapshot.work.admission != null) checkPrefix(snapshot.work.admission);
    if (snapshot.work.latest_final != null) {
      canonicalUuid(snapshot.work.latest_final.publication);
      checkPrefix(snapshot.work.latest_final.receipt);
    }
  }
  const calls = snapshot.final_answer == null ? snapshot.calls : [...snapshot.calls, snapshot.final_answer];
  for (const call of calls) {
    checkedTurn(flow, call.lease);
    canonicalUuid(call.id);
    canonicalUuid(call.run);
    source(active != null && sameTurn(active, call.lease), "Live call belongs to an inactive turn");
    for (const part of call.parts) {
      source(sameId(call.id, part.id.call) && call.attempt === part.id.attempt,
        "Draft part differs from its original call");
    }
  }
  for (const handoff of snapshot.handoffs) {
    checkedTurn(flow, handoff.lease);
    canonicalUuid(handoff.publication);
    canonicalUuid(handoff.run);
    checkPrefix(handoff.receipt);
    source(handoff.item.commit === handoff.receipt.sequence, "Draft handoff differs from its original record");
    for (const part of handoff.parts) canonicalUuid(part.live.call);
  }
}

function ordinal(value: number): void {
  source(Number.isSafeInteger(value) && value >= 0, "History revision or offset is outside the client range");
}

function historyHead(value: Dtos["HistoryHead"]): void {
  canonicalUuid(value.branch);
  ordinal(value.version);
}

function sameHead(expected: Dtos["HistoryHead"], actual: Dtos["HistoryHead"]): void {
  historyHead(actual);
  source(sameId(expected.branch, actual.branch) && expected.version === actual.version,
    "History reply differs from its original head");
}

function historySource(flow: FlowSource, value: Dtos["HistorySource"]): void {
  sameFlow(flow, value.flow);
  canonicalUuid(value.branch);
  durableCursor(value.cursor, flow);
}

function withinHistory(receipt: DurableCursor, through: DurableCursor): void {
  source(receipt.sequence <= through.sequence, "History receipt is outside its observed boundary");
  if (receipt.sequence === through.sequence) sameReceipt(through, receipt);
}

function historyLease(flow: FlowSource, lease: Dtos["InputTurn"]): void {
  sameFlow(flow, lease.flow);
  canonicalUuid(lease.turn);
  canonicalUuid(lease.run);
  ordinal(lease.epoch);
}

function sameLease(expected: Dtos["InputTurn"], actual: Dtos["InputTurn"]): void {
  sameFlow(expected.flow, actual.flow);
  source(sameId(expected.turn, actual.turn) && sameId(expected.run, actual.run) && expected.epoch === actual.epoch,
    "History reply differs from the reviewed invocation");
}

function historyIntent(request: Dtos["HistoryReviewRequest"]): void {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
  historyHead(request.expected_head);
  const { target, flow, expected_head } = request;
  source(!sameId(target.branch, expected_head.branch), "History target is already selected");
  if (target.kind === "restore") return;
  historySource(flow, target.observed);
  source(sameId(expected_head.branch, target.observed.branch), "History target uses another observed branch");
  historyLease(flow, target.cutoff.lease);
  durableCursor(target.cutoff.receipt, flow);
  withinHistory(target.cutoff.receipt, target.observed.cursor);
  if (target.cutoff.kind === "before_user_turn") canonicalUuid(target.cutoff.input);
}

function sameHistoryIntent(expected: Dtos["HistoryReviewRequest"], actual: Dtos["HistoryOperationRequest"]): void {
  sameFlow(expected.flow, actual.flow);
  sameHead(expected.expected_head, actual.expected_head);
  source(sameId(expected.request_id, actual.request_id), "History reply belongs to another operation");
  const left = expected.target;
  const right = actual.target;
  source(left.kind === right.kind && sameId(left.branch, right.branch), "History reply changed the requested branch action");
  if (left.kind === "restore" || right.kind === "restore") return;
  sameReceipt(left.observed.cursor, right.observed.cursor);
  sameReceipt(left.cutoff.receipt, right.cutoff.receipt);
  sameLease(left.cutoff.lease, right.cutoff.lease);
  source(left.cutoff.kind === right.cutoff.kind, "History reply changed the selected cutoff");
  if (left.cutoff.kind === "before_user_turn" && right.cutoff.kind === "before_user_turn") {
    source(sameId(left.cutoff.input, right.cutoff.input), "History reply changed the selected User input");
  }
}

function historyConfirmation(request: Dtos["HistoryOperationRequest"]): void {
  historyIntent(request);
  ordinal(request.execution_revision);
  if (request.active != null) historyLease(request.flow, request.active);
  if (request.goal != null) ordinal(request.goal.revision);
  for (const item of request.queued) {
    canonicalUuid(item.message);
    durableCursor(item.revision, request.flow);
  }
}

function historySelection(request: Dtos["HistoryOperationRequest"], selected: Dtos["HistorySelection"]): void {
  const { target, flow } = request;
  source(sameId(target.branch, selected.branch), "History selection differs from the requested branch");
  if (target.kind === "restore") {
    source(selected.kind === "restore", "History selection changed the requested action");
    return;
  }
  source(selected.kind === "create", "History selection changed the requested action");
  historySource(flow, selected.parent);
  source(sameId(target.observed.branch, selected.parent.branch), "History selection changed the source branch");
  if (target.cutoff.kind === "after_completed_turn") sameReceipt(target.cutoff.receipt, selected.parent.cursor);
  else source(selected.parent.cursor.sequence < target.cutoff.receipt.sequence,
    "A before-turn selection must precede the selected input receipt");
}

function historyQuery(request: Dtos["HistoryOperationQuery"]): void {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
}

function historyRecord(query: Dtos["HistoryOperationQuery"], record: Dtos["HistoryOperationRecord"]): void {
  sameFlow(query.flow, record.request.flow);
  source(sameId(query.request_id, record.request.request_id), "History reply belongs to another operation");
  historyConfirmation(record.request);
  historySelection(record.request, record.selection);
  durableCursor(record.accepted, query.flow);
  if (record.cancellation != null) {
    canonicalUuid(record.cancellation.request_id);
    durableCursor(record.cancellation.receipt, query.flow);
    source(record.request.active != null && record.cancellation.receipt.sequence > record.accepted.sequence,
      "Cancellation lacks its reviewed invocation or accepted operation");
  }
  const { status } = record;
  if (status.state === "preparing") return;
  if (status.state === "stopping") {
    source(record.cancellation != null, "Stopping has no exact cancellation acknowledgement");
    return;
  }
  durableCursor(status.receipt, query.flow);
  source(status.receipt.sequence > (record.cancellation?.receipt.sequence ?? record.accepted.sequence),
    "History outcome predates its operation");
  if (status.state === "ready") {
    source((record.request.active != null) === (status.completion != null),
      "History readiness lacks the reviewed invocation completion");
    if (status.completion != null) {
      durableCursor(status.completion, query.flow);
      withinHistory(status.completion, status.receipt);
    }
  }
  if (status.state === "applied") {
    historyHead(status.head);
    source(sameId(record.selection.branch, status.head.branch) &&
      status.head.version === record.request.expected_head.version + 1,
    "Applied history head differs from the reviewed selection");
  }
}

const historyBranches = checked(methods["flow.history_branches"], (request) => {
  flowSource(request.flow);
  historyHead(request.expected_head);
  ordinal(request.offset);
  pageLimit(request.limit, 100);
}, (request, page) => {
  sameFlow(request.flow, page.flow);
  sameHead(request.expected_head, page.head);
  durableCursor(page.observed, request.flow);
  ordinal(page.total);
  const end = request.offset + page.branches.length;
  source(page.branches.length === Math.min(request.limit, page.total - request.offset) &&
    (page.next_offset ?? null) === (end < page.total ? end : null),
  "History branch page has an unrelated continuation");
  for (const branch of page.branches) {
    canonicalUuid(branch.id);
    durableCursor(branch.created, request.flow);
    withinHistory(branch.created, page.observed);
    if (branch.parent != null) {
      historySource(request.flow, branch.parent);
      source(branch.parent.cursor.sequence < branch.created.sequence, "History branch parent must precede its creation");
    }
  }
});

const historyReview = checked(methods["flow.history_review"], historyIntent, (request, review) => {
  historyConfirmation(review.request);
  sameHistoryIntent(request, review.request);
  historySelection(review.request, review.selection);
  for (const input of review.admitted_inputs) canonicalUuid(input);
  for (const input of review.recoverable_inputs ?? []) canonicalUuid(input);
});

function forkCutoff(flow: FlowSource, cutoff: Dtos["ConversationCutoff"], through: DurableCursor): void {
  historyLease(flow, cutoff.lease);
  durableCursor(cutoff.receipt, flow);
  withinHistory(cutoff.receipt, through);
  if (cutoff.kind === "before_user_turn") canonicalUuid(cutoff.input);
}

function forkReviewIntent(request: Dtos["ForkSourceReviewRequest"]): void {
  const { observed, expected_head, cutoff } = request;
  historyHead(expected_head);
  historySource(observed.flow, observed);
  source(sameId(observed.branch, expected_head.branch), "Fork review uses a different branch");
  if (cutoff != null) forkCutoff(observed.flow, cutoff, observed.cursor);
}

const forkSourceReview = checked(methods["flow.fork_source_review"], forkReviewIntent, (request, review) => {
  const { flow, branch, cursor } = request.observed;
  sameHead(request.expected_head, review.head);
  historySource(flow, review.observed);
  historySource(flow, review.source);
  source(sameId(branch, review.observed.branch) && sameId(branch, review.source.branch), "Fork review changed the source branch");
  sameReceipt(cursor, review.observed.cursor);
  withinHistory(review.source.cursor, cursor);
  journalCursor(review.catalog, flow.session_id);
  ordinal(review.excluded_turns);
  ordinal(review.history_records);
  ordinal(review.snapshot_bytes);
  ordinal(review.asset_copy_bytes);
  const selected = review.selected;
  if (request.cutoff != null) {
    source(selected?.kind === request.cutoff.kind, "Fork review changed the requested cutoff");
    sameReceipt(request.cutoff.receipt, selected.receipt);
    sameLease(request.cutoff.lease, selected.lease);
    if (selected.kind === "before_user_turn" && request.cutoff.kind === "before_user_turn")
      source(sameId(selected.input, request.cutoff.input), "Fork review changed the selected User input");
  } else {
    source(selected?.kind !== "before_user_turn", "Fork review returned a different cutoff kind");
  }
  if (selected != null) forkCutoff(flow, selected, cursor);
  if (selected?.kind === "before_user_turn") {
    source(review.admission != null, "Fork review is missing the containing turn admission");
    durableCursor(review.admission, flow);
    withinHistory(review.admission, selected.receipt);
    source(review.admission.sequence === review.source.cursor.sequence + 1, "Fork review changed the containing turn boundary");
  } else {
    source(review.admission == null, "Fork review returned an unrelated turn admission");
    if (selected?.kind === "after_completed_turn") sameReceipt(selected.receipt, review.source.cursor);
  }
});

function forkOutcome(flow: FlowSource, operation: string, outcome: Dtos["ForkOperationResponse"]): void {
  sameFlow(flow, outcome.source);
  source(sameId(operation, outcome.operation_id), "Fork outcome belongs to another operation");
  const progress = outcome.progress;
  if (progress.state === "unseen") return;
  flowSource(progress.destination);
  source(!sameId(progress.destination.session_id, flow.session_id), "Fork destination must be a separate Session");
  if (progress.state === "ready") {
    durableCursor(progress.activation, progress.destination);
    source(/^[0-9a-f]{64}$/.test(progress.publication_digest), "Fork is missing its complete publication digest");
  }
}

const forkCreate = checked(methods["session.fork_create"], (request) => {
  forkReviewIntent(request.review);
  canonicalUuid(request.operation_id);
  const observed = request.review.observed;
  historySource(observed.flow, request.source);
  source(sameId(observed.branch, request.source.branch), "Fork uses a different reviewed branch");
  withinHistory(request.source.cursor, observed.cursor);
  journalCursor(request.catalog, observed.flow.session_id);
  ordinal(request.asset_copy_bytes);
}, (request, outcome) => forkOutcome(request.review.observed.flow, request.operation_id, outcome));

const forkStatus = checked(methods["session.fork_status"], (request) => {
  flowSource(request.source);
  canonicalUuid(request.operation_id);
}, (request, outcome) => forkOutcome(request.source, request.operation_id, outcome));

const historyBegin = checked(methods["flow.history_begin"], historyConfirmation, (request, record) => {
  historyRecord(request, record);
  const actual = record.request;
  sameHistoryIntent(request, actual);
  source(request.execution_revision === actual.execution_revision &&
    (request.active != null) === (actual.active != null) &&
    request.goal?.id === actual.goal?.id && request.goal?.revision === actual.goal?.revision &&
    request.queued.length === actual.queued.length, "History acknowledgement changed the reviewed operation");
  if (request.active != null && actual.active != null) sameLease(request.active, actual.active);
  for (const [index, item] of request.queued.entries()) {
    const accepted = actual.queued[index];
    source(accepted != null && sameId(item.message, accepted.message), "History acknowledgement changed the reviewed queue");
    sameReceipt(item.revision, accepted.revision);
  }
});

const historyStatus = checked(methods["flow.history_status"], historyQuery, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(sameId(request.request_id, result.request_id), "History status belongs to another operation");
  if (result.operation != null) historyRecord(request, result.operation);
});

const releaseHistoryHold = checked(methods["flow.history_release_hold"], request => {
  flowSource(request.flow);
  historySource(request.flow, request);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  if (result.released == null) return;
  historyRecord({ flow: request.flow, request_id: result.released.request.request_id }, result.released);
  const status = result.released.status;
  source(status.state === "aborted" && status.receipt.sequence > request.cursor.sequence,
    "History hold release did not acknowledge an abort");
  withinHistory(result.released.accepted, request.cursor);
});

const historyRecoverInput = checked(methods["flow.history_recover_input"], (request) => {
  historyQuery(request);
  canonicalUuid(request.input);
  historyHead(request.applied_head);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(sameId(request.request_id, result.request_id) && sameId(request.input, result.input),
    "History recovery belongs to another operation or input");
  sameHead(request.applied_head, result.head);
  durableCursor(result.acceptance, request.flow);
  const candidates = result.recoverable_inputs.map(canonicalUuid);
  source(new Set(candidates).size === candidates.length && candidates.includes(canonicalUuid(result.input)),
    "Recovered input is absent from the original operation");
});

function questionIdentity(identity: Dtos["QuestionIdentity"]): void {
  const target = flowSource(identity.source);
  const question = canonicalUuid(identity.question_id);
  const request = canonicalUuid(identity.request_id);
  source(question !== target.instance_id && question !== request, "Quick Ask identities must be independent");
}

function sameQuestion(expected: Dtos["QuestionIdentity"], actual: Dtos["QuestionIdentity"]): void {
  sameFlow(expected.source, actual.source);
  source(sameId(expected.question_id, actual.question_id) && sameId(expected.request_id, actual.request_id),
    "Quick Ask reply belongs to another request");
}

function questionReceipt(identity: Dtos["QuestionIdentity"], receipt: Dtos["QuestionStartReceipt"]): void {
  historySource(identity.source, receipt.source);
  canonicalUuid(receipt.message_id);
  for (const position of [receipt.launch, receipt.accepted]) {
    questionPosition(identity, receipt.launch.host_generation, position);
  }
  source(receipt.accepted.sequence >= receipt.launch.sequence &&
    (receipt.accepted.sequence !== receipt.launch.sequence || receipt.accepted.digest === receipt.launch.digest),
  "Quick Ask acceptance is outside the original temporary history");
}

function questionPosition(identity: Dtos["QuestionIdentity"], host: string, position: Dtos["QuestionPosition"]): void {
  source(sameId(host, position.host_generation) && sameId(identity.question_id, position.flow_id) &&
    Number.isSafeInteger(position.sequence) && position.sequence > 0 && /^[0-9a-f]{64}$/i.test(position.digest),
    "Quick Ask receipt does not belong to the temporary Flow");
}

const startQuestion = checked(methods["question.start"], (request) => {
  questionIdentity(request.identity);
  canonicalUuid(request.owner_generation);
  historyHead(request.expected_head);
  historySource(request.identity.source, request.observed);
  source(sameId(request.expected_head.branch, request.observed.branch), "Quick Ask source branch changed");
}, (request, result) => {
  sameQuestion(request.identity, result.identity);
  source(sameId(request.owner_generation, result.owner_generation), "Quick Ask Session owner changed");
  questionReceipt(request.identity, result.receipt);
  source(sameId(result.receipt.source.branch, request.expected_head.branch), "Quick Ask capture changed branches");
  withinHistory(request.observed.cursor, result.receipt.source.cursor);
});

const questionStatus = checked(methods["question.status"], (request) => {
  questionIdentity(request.identity);
  if (request.owner_generation != null) canonicalUuid(request.owner_generation);
}, (request, result) => {
  sameQuestion(request.identity, result.identity);
  if (result.owner_generation != null) canonicalUuid(result.owner_generation);
  if (request.owner_generation != null && (result.owner_generation == null ||
      !sameId(request.owner_generation, result.owner_generation))) {
    source(result.attempt.state === "retired", "Quick Ask status belongs to a different Session owner");
  }
  if (result.attempt.state === "accepted") {
    source(result.owner_generation != null, "Quick Ask acceptance requires an original owner");
    questionReceipt(request.identity, result.attempt.receipt);
  }
});

function questionPageRequest(request: Dtos["ReadQuestionTranscriptRequest"]): void {
  questionIdentity(request.identity);
  canonicalUuid(request.owner_generation);
  canonicalUuid(request.host_generation);
  pageLimit(request.limit, 32);
  if (request.after != null) questionPosition(request.identity, request.host_generation, request.after);
}

function questionPageResponse(
  request: Dtos["ReadQuestionTranscriptRequest"], result: Dtos["ReadQuestionTranscriptResponse"],
): void {
  sameQuestion(request.identity, result.identity);
  source(sameId(request.owner_generation, result.owner_generation) &&
    sameId(request.host_generation, result.host_generation), "Quick Ask transcript owner changed");
  const transcript = result.transcript;
  if (transcript.state === "capacity") {
    ordinal(transcript.allowed);
    ordinal(transcript.required_at_least);
    source(transcript.required_at_least > transcript.allowed, "Invalid Quick Ask transcript capacity");
  }
  if (transcript.state !== "ready") return;
  source(transcript.batches.length <= request.limit && (!transcript.has_more || transcript.batches.length > 0),
    "Quick Ask returned an invalid transcript page");
  let last = request.after ?? null;
  for (const batch of transcript.batches) {
    questionPosition(request.identity, request.host_generation, batch.receipt);
    source(batch.receipt.sequence === (last?.sequence ?? 0) + 1, "Quick Ask transcript batches are not consecutive");
    last = batch.receipt;
    const ids = new Set<string>();
    for (const item of batch.items) {
      const { commit, fact, item: index, message } = item.id;
      source(commit === last.sequence && item.user_turn == null && item.completed_turn == null && item.imported_from == null,
        "Quick Ask row belongs to another publication");
      const key = [fact, index, message].join("/");
      for (const field of [fact, index, message]) ordinal(field);
      source(!ids.has(key), "Quick Ask returned a duplicate transcript row");
      ids.add(key);
      if (item.body.kind === "message") source(item.body.role !== "system", "Quick Ask exposed a system message");
      if (item.work != null) checkedTurn({
        session_id: request.identity.source.session_id, instance_id: request.identity.question_id,
      }, item.work.lease);
    }
  }
  if (transcript.next != null) questionPosition(request.identity, request.host_generation, transcript.next);
  source((last?.sequence ?? null) === (transcript.next?.sequence ?? null) && last?.digest === transcript.next?.digest,
    "Quick Ask continuation differs from the last complete publication");
}

const questionTranscript = checked(methods["question.transcript"], questionPageRequest, questionPageResponse);

const questionObserve = checked(methods["question.observe"], ({ page, known }) => {
  questionPageRequest(page);
  if (known != null) {
    source(sameId(known.host_generation, page.host_generation), "Draft edition belongs to another Quick Ask host");
    canonicalUuid(known.worker_incarnation);
    ordinal(known.revision);
  }
}, ({ page, known }, result) => {
  questionPageResponse(page, result.page);
  const draft = result.drafts;
  if (draft == null) return;
  const transcript = result.page.transcript;
  source(transcript.state === "ready" && sameId(draft.edition.host_generation, page.host_generation),
    "Draft snapshot belongs to another Quick Ask owner");
  canonicalUuid(draft.edition.worker_incarnation);
  ordinal(draft.edition.revision);
  if (known != null) {
    source(sameId(known.worker_incarnation, draft.edition.worker_incarnation) && draft.edition.revision > known.revision,
      "Draft snapshot does not follow the observed Quick Ask edition");
  }
  questionPosition(page.identity, page.host_generation, draft.after);
  if (transcript.state === "ready") {
    const installed = [page.after, ...transcript.batches.map(batch => batch.receipt)]
      .find(position => position?.sequence === draft.after.sequence);
    if (installed != null) withinQuestionHistory(installed, draft.after);
  }
  draftContent(questionFlow(page.identity), draft, (position) => {
    questionPosition(page.identity, page.host_generation, position);
    withinQuestionHistory(position, draft.after);
  });
});

function questionTarget(question: Dtos["QuestionTarget"], id?: string | null): void {
  questionIdentity(question.identity);
  canonicalUuid(question.owner_generation);
  canonicalUuid(question.host_generation);
  if (id == null) return;
  const request = canonicalUuid(id);
  source(request !== canonicalUuid(question.identity.request_id) && request !== canonicalUuid(question.identity.question_id),
    "Quick Ask operation requires an independent request identity");
}

function sameQuestionTarget(expected: Dtos["QuestionTarget"], actual: Dtos["QuestionTarget"]): void {
  sameQuestion(expected.identity, actual.identity);
  source(sameId(expected.owner_generation, actual.owner_generation) && sameId(expected.host_generation, actual.host_generation),
    "Quick Ask reply belongs to another owner");
}

const questionImage = checked(methods["question.image"], ({ locator }) => {
  const { question, position, item } = locator;
  questionTarget(question);
  questionPosition(question.identity, question.host_generation, position);
  source(item.commit === position.sequence && item.item === 0, "Quick Ask image is outside its publication");
}, ({ locator }, result) => {
  if (result.state !== "ready") return;
  const actual = result.locator;
  sameQuestionTarget(locator.question, actual.question);
  questionPosition(locator.question.identity, locator.question.host_generation, actual.position);
  source(actual.position.sequence === locator.position.sequence && actual.position.digest === locator.position.digest &&
    conversationItemKey(actual.item) === conversationItemKey(locator.item) && actual.part === locator.part,
    "Quick Ask image reply differs from its original publication");
});

function questionFlow({ source, question_id }: Dtos["QuestionIdentity"]): FlowSource {
  return { session_id: source.session_id, instance_id: question_id };
}

function withinQuestionHistory(receipt: Dtos["QuestionPosition"], through: Dtos["QuestionPosition"]): void {
  source(through.sequence > receipt.sequence || (through.sequence === receipt.sequence && through.digest === receipt.digest),
    "Quick Ask receipt is outside the observed history");
}

function sameQuestionFollowup(
  request: Dtos["QuestionFollowupStatusRequest"], result: Dtos["QuestionFollowupStatusResponse"] | Dtos["QuestionFollowupResponse"],
): void {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.followup_request_id, result.followup_request_id), "Quick Ask follow-up reply changed identity");
}

const questionFollowup = checked(methods["question.followup"], (request) => {
  questionTarget(request.question, request.followup_request_id);
  questionPosition(request.question.identity, request.question.host_generation, request.observed);
}, (request, result) => {
  sameQuestionFollowup(request, result);
  canonicalUuid(result.message_id);
  questionPosition(request.question.identity, request.question.host_generation, result.accepted);
  source(result.accepted.sequence > request.observed.sequence, "Quick Ask acceptance precedes the observed publication");
});

const questionFollowupStatus = checked(methods["question.followup_status"], (request) => {
  questionTarget(request.question, request.followup_request_id);
}, (request, result) => {
  sameQuestionFollowup(request, result);
  if (result.followup.state !== "observed") return;
  const { identity, host_generation } = request.question;
  const { message_id, accepted, observed_receipt, input } = result.followup.observation;
  canonicalUuid(message_id);
  questionPosition(identity, host_generation, accepted);
  questionPosition(identity, host_generation, observed_receipt);
  const receipt = input.state === "pending" ? accepted : input.receipt;
  questionPosition(identity, host_generation, receipt);
  withinQuestionHistory(accepted, receipt);
  withinQuestionHistory(receipt, observed_receipt);
  if (input.state === "committed") checkedTurn(questionFlow(identity), input.lease);
});

const questionExecution = checked(methods["question.execution"], (request) => {
  questionTarget(request.question, request.stop_request_id);
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  source(request.stop_request_id == null ? result.stop_request_id == null :
    result.stop_request_id != null && sameId(request.stop_request_id, result.stop_request_id), "Quick Ask stop lookup changed identity");
  if (result.execution.state !== "observed") return;
  const { identity, host_generation } = request.question;
  const { cursor, revision, stoppable, phase, stop } = result.execution.observation;
  questionPosition(identity, host_generation, cursor);
  ordinal(revision);
  if (stoppable != null) {
    source(phase === "running" || phase === "waiting" || phase === "finishing", "Quick Ask execution is not stoppable");
    checkedTurn(questionFlow(identity), stoppable);
    ordinal(stoppable.epoch);
  }
  if (stop != null) {
    source(request.stop_request_id != null, "Quick Ask returned an unrequested stop receipt");
    questionPosition(identity, host_generation, stop.accepted);
    if (stop.applied != null) {
      questionPosition(identity, host_generation, stop.applied);
      source(stop.applied.sequence > stop.accepted.sequence, "Quick Ask stop precedes its application");
    }
    withinQuestionHistory(stop.applied ?? stop.accepted, cursor);
  }
});

const questionStop = checked(methods["question.stop"], (request) => {
  questionTarget(request.question, request.stop_request_id);
  ordinal(request.expected_revision);
  checkedTurn(questionFlow(request.question.identity), request.lease);
  ordinal(request.lease.epoch);
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.stop_request_id, result.stop_request_id), "Quick Ask stop reply changed identity");
  questionPosition(request.question.identity, request.question.host_generation, result.accepted);
});

function sameDiscard(request: Dtos["QuestionDiscardStatusRequest"], result: Dtos["QuestionDiscardResponse"]): void {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.discard_request_id, result.discard_request_id), "Quick Ask discard reply changed identity");
}

const questionDiscard = checked(methods["question.discard"], (request) => {
  questionTarget(request.question, request.discard_request_id);
  questionPosition(request.question.identity, request.question.host_generation, request.observed);
}, (request, result) => {
  sameDiscard(request, result);
  source(result.discard === "discarded", "Quick Ask discard did not finish");
});

const questionDiscardStatus = checked(methods["question.discard_status"], (request) => {
  questionTarget(request.question, request.discard_request_id);
}, sameDiscard);

function refreshReceipt(question: Dtos["QuestionTarget"], receipt: Dtos["QuestionRefreshReceipt"]): void {
  historySource(question.identity.source, receipt.source);
  questionPosition(question.identity, question.host_generation, receipt.applied);
}

const questionRefresh = checked(methods["question.refresh"], (request) => {
  questionTarget(request.question, request.refresh_request_id);
  questionPosition(request.question.identity, request.question.host_generation, request.expected);
  historyHead(request.source_head);
  historySource(request.question.identity.source, request.observed_source);
  source(sameId(request.source_head.branch, request.observed_source.branch), "Quick Ask refresh source branch changed");
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.refresh_request_id, result.refresh_request_id), "Quick Ask refresh reply changed identity");
  refreshReceipt(request.question, result.receipt);
  source(sameId(request.source_head.branch, result.receipt.source.branch), "Quick Ask refresh captured another branch");
  withinHistory(request.observed_source.cursor, result.receipt.source.cursor);
  source(result.receipt.applied.sequence > request.expected.sequence, "Quick Ask refresh did not advance its context");
});

const questionRefreshStatus = checked(methods["question.refresh_status"], (request) => {
  questionTarget(request.question, request.refresh_request_id);
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.refresh_request_id, result.refresh_request_id), "Quick Ask refresh reply changed identity");
  if (result.refresh.state === "applied") refreshReceipt(request.question, result.refresh.receipt);
});

function keepResponse(request: Dtos["QuestionKeepStatusRequest"], result: Dtos["QuestionKeepResponse"]): void {
  sameQuestionTarget(request.question, result.question);
  source(sameId(request.keep_request_id, result.keep_request_id), "Quick Ask Keep reply changed identity");
  const keep = result.keep;
  if (keep.state !== "published" && keep.state !== "installed") return;
  const { flow, source: temporary, destination, outputs_digest } = keep.receipt;
  sameFlow(questionFlow(request.question.identity), flow);
  questionPosition(request.question.identity, request.question.host_generation, temporary);
  durableCursor(destination, flow);
  source(destination.sequence === temporary.sequence && /^blake3:[0-9a-f]{64}$/.test(outputs_digest),
    "Quick Ask Keep receipt does not match its original boundary");
}

const questionKeep = checked(methods["question.keep"], (request) => {
  questionTarget(request.question, request.keep_request_id);
  questionPosition(request.question.identity, request.question.host_generation, request.expected);
}, (request, result) => {
  keepResponse(request, result);
  const keep = result.keep;
  source(keep.state === "pending" || keep.state === "published" || keep.state === "installed", "Quick Ask Keep reply did not identify its publication");
  if (keep.state !== "pending") {
    source(keep.receipt.source.sequence === request.expected.sequence && keep.receipt.source.digest === request.expected.digest,
      "Quick Ask Keep copied another temporary boundary");
  }
});

const questionKeepStatus = checked(methods["question.keep_status"], (request) => {
  questionTarget(request.question, request.keep_request_id);
}, keepResponse);

const questionKeepInstalled = checked(methods["question.keep_installed"], (request) => {
  questionTarget(request.question, request.keep_request_id);
  durableCursor(request.installed, questionFlow(request.question.identity));
}, (request, result) => {
  keepResponse(request, result);
  source(result.keep.state === "installed", "Quick Ask has no installation receipt");
  sameReceipt(request.installed, result.keep.receipt.destination);
});

const questionModelCheck = checked(methods["question.model_check"], (request) => {
  questionTarget(request.question);
  questionPosition(request.question.identity, request.question.host_generation, request.expected);
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  questionPosition(request.question.identity, request.question.host_generation, result.checked);
  source(result.checked.sequence === request.expected.sequence && result.checked.digest === request.expected.digest,
    "Quick Ask model check used another transcript boundary");
  source(result.model.trim().length > 0, "Quick Ask model check has no resolved model");
});

const questionModelOptions = checked(methods["question.model_options"], (request) => {
  flowSource(request.flow);
  if (request.question) {
    questionTarget(request.question);
    sameFlow(request.flow, request.question.identity.source);
  }
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  if (request.question && result.question) sameQuestionTarget(request.question, result.question);
  else source(request.question == null && result.question == null, "Quick Ask model source changed");
  if (result.model.status === "ready") source(result.model.key === request.model, "Quick Ask model preview changed its key");
  if (result.catalog) source(request.catalog_query != null && result.catalog.rows.length <= 128, "Quick Ask catalog differs from the requested search");
});

const questionPromptSuggestion = checked(methods["question.prompt_suggestion"], (request) => {
  questionTarget(request.question);
  questionPosition(request.question.identity, request.question.host_generation, request.observed);
}, (request, result) => {
  sameQuestionTarget(request.question, result.question);
  questionPosition(request.question.identity, request.question.host_generation, result.observed);
  source(result.observed.sequence === request.observed.sequence && result.observed.digest === request.observed.digest,
    "Quick Ask prompt suggestion used another transcript boundary");
});

const flowPromptSuggestion = checked(methods["flow.prompt_suggestion"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.head.branch);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(sameId(request.head.branch, result.head.branch) && request.head.version === result.head.version,
    "Prompt suggestion belongs to another conversation head");
});

const historyActions = {
  stop: checked(methods["flow.history_stop"], historyQuery, historyRecord),
  apply: checked(methods["flow.history_apply"], historyQuery, (query, record) => {
    historyRecord(query, record);
    source(record.status.state === "applied", "Apply has no committed history head");
  }),
  abort: checked(methods["flow.history_abort"], historyQuery, (query, record) => {
    historyRecord(query, record);
    source(record.status.state === "aborted", "Abort has no committed cancellation of the history operation");
  }),
};

const composer = checked(methods["flow.composer"], (request) => {
  flowSource(request.flow);
}, composerResult);

const prepareComposer = checked(methods["flow.composer.prepare"], (request) => {
  flowSource(request.flow);
}, composerResult);

function composerResult(request: Dtos["FlowRequest"], response: Dtos["FlowComposerResponse"]): void {
  sameFlow(request.flow, response.flow);
  if (response.edit_revisions) {
    for (const key of ["model", "reasoning", "trust_mode", "escalation"] as const)
      source(/^[0-9a-f]{64}$/.test(response.edit_revisions[key]), "Composer update lacks an original field revision");
  }
}

function composerPreferenceResult(request: Dtos["ComposerPreferenceStatusRequest"], result: Dtos["ComposerPreferenceResponse"]): void {
  sameFlow(request.flow, result.flow);
  source(sameId(request.request_id, result.request_id), "Composer preference reply belongs to another request");
}

const setComposerPreference = checked(methods["flow.composer.preference.set"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
  source(/^[0-9a-f]{64}$/.test(request.expected_revision), "Composer update requires its observed field revision");
}, (request, result) => {
  composerPreferenceResult(request, result);
  source(result.outcome.status !== "not_found", "Composer write has no typed acknowledgement");
});

const composerPreferenceStatus = checked(methods["flow.composer.preference.status"], (request) => {
  flowSource(request.flow);
  canonicalUuid(request.request_id);
}, composerPreferenceResult);

function manualCompactReceipt(receipt: Dtos["ManualCompactReceipt"]) {
  canonicalUuid(receipt.revision);
  source((receipt.outcome.state === "idle") === (receipt.request_id == null), "Compaction receipt has no request identity");
  if (receipt.request_id != null) canonicalUuid(receipt.request_id);
  if (receipt.head != null) historyHead(receipt.head);
  if (receipt.outcome.state === "applied") {
    ordinal(receipt.outcome.before_tokens);
    ordinal(receipt.outcome.after_tokens);
    source(receipt.outcome.after_tokens < receipt.outcome.before_tokens, "Invalid committed compaction size");
  }
}

const flowSuggestion = checked(methods["flow.suggest"], request => {
  flowSource(request.flow);
  historyHead(request.head);
  if (request.action.kind !== "inspect") canonicalUuid(request.action.revision);
  if (request.action.kind === "generate") canonicalUuid(request.action.request_id);
}, (request, response) => {
  sameFlow(request.flow, response.flow);
  sameHead(request.head, response.head);
  canonicalUuid(response.revision);
  if (request.action.kind === "install" || request.action.kind === "discard")
    source(sameId(request.action.revision, response.revision), "Suggestion receipt belongs to another proposal");
  if (response.outcome.state === "review") {
    source(Number.isSafeInteger(response.outcome.remaining_ms) && response.outcome.remaining_ms >= 0 && response.outcome.remaining_ms <= 300_000, "Invalid suggestion expiry");
    source(/^[a-z][a-z0-9_]*$/.test(response.outcome.name) && response.outcome.source.length > 0 &&
      new TextEncoder().encode(response.outcome.source).length <= 65536, "Invalid proposal source");
  }
});

const compactStart = checked(methods["flow.compact_start"], request => {
  flowSource(request.flow);
  historyHead(request.head);
  canonicalUuid(request.expected_revision);
  canonicalUuid(request.request_id);
}, (request, response) => {
  sameFlow(request.flow, response.flow);
  manualCompactReceipt(response.receipt);
  source(response.receipt.head != null && response.receipt.request_id != null && sameId(request.request_id, response.receipt.request_id), "Compaction receipt belongs to another request");
  sameHead(request.head, response.receipt.head!);
});

const interactions = checked(methods["flow.interactions"], (request) => {
  flowSource(request.flow);
  historyHead(request.head);
}, (request, response) => {
  sameFlow(request.flow, response.flow);
  sameHead(request.head, response.head);
  if (response.state !== "ready") return;
  source(response.host_generation.length > 0, "Pending interactions have no owner generation");
  if (response.manual_compact) manualCompactReceipt(response.manual_compact);
  const ids = new Set<string>();
  for (const form of response.forms) {
    const id = canonicalUuid(form.id);
    source(!ids.has(id), "Repeated pending interaction");
    ids.add(id);
    canonicalUuid(form.run_id);
  }
  if (response.compact != null) {
    const review = response.compact;
    source(!ids.has(canonicalUuid(review.id)), "Repeated pending interaction");
    ordinal(review.slice_count);
    ordinal(review.range_start);
    ordinal(review.range_end);
    ordinal(review.tokens_before);
    source(review.range_start <= review.range_end, "Invalid Compact review range");
  }
});

function interactionOperation(operation: Dtos["FlowInteractionOperation"]): void {
  flowSource(operation.flow);
  historyHead(operation.head);
  canonicalUuid(operation.interaction_id);
  canonicalUuid(operation.request_id);
  source(operation.host_generation.length > 0, "Pending interaction has no owner generation");
}

function sameInteractionOperation(expected: Dtos["FlowInteractionOperation"], operation: Dtos["FlowInteractionOperation"]): void {
  interactionOperation(operation);
  sameFlow(expected.flow, operation.flow);
  sameHead(expected.head, operation.head);
  source(expected.host_generation === operation.host_generation &&
    expected.kind === operation.kind &&
    sameId(expected.interaction_id, operation.interaction_id) &&
    sameId(expected.request_id, operation.request_id), "Interaction reply belongs to another operation");
}

function interactionResult(expected: Dtos["FlowInteractionOperation"], { operation, outcome }: Dtos["FlowInteractionReplyResponse"]): void {
  sameInteractionOperation(expected, operation);
  switch (outcome.state) {
    case "deferred":
      source(expected.kind === "deferred_form", "Unexpected deferred form receipt");
      canonicalUuid(outcome.message_id);
      durableCursor(outcome.accepted, expected.flow);
      break;
    case "dismissed":
      source(expected.kind === "deferred_form", "Unexpected deferred form dismissal");
      break;
    case "resumed":
      source(expected.kind === "waiting_form", "Unexpected resumed form");
      break;
    case "decided":
      source(expected.kind === "compact_review", "Unexpected Compact decision");
      break;
  }
}

const replyInteraction = checked(methods["flow.interaction_reply"], (request) => {
  interactionOperation(request.operation);
  const form = request.reply.kind === "answer_form" || request.reply.kind === "reject_form";
  source(form === (request.operation.kind !== "compact_review"), "Reply does not match the interaction kind");
}, (request, response) => interactionResult(request.operation, response));

const interactionStatus = checked(methods["flow.interaction_status"], interactionOperation, interactionResult);
const compactResult = checked(methods["flow.compact_result"], (operation) => {
  interactionOperation(operation);
  source(operation.kind === "compact_review", "Expected a Compact review operation");
}, (request, { operation, result }) => {
  sameInteractionOperation(request, operation);
  if (result.state === "applied") durableCursor(result.checkpoint, request.flow);
});

const inboxPage = checked(methods["flow.inbox"], (request) => {
  flowSource(request.flow);
  ordinal(request.offset ?? 0);
}, (request, response) => {
  sameFlow(request.flow, response.flow);
  historyHead(response.head);
  const cursor = durableCursor(response.cursor, request.flow);
  ordinal(response.offset);
  ordinal(response.total);
  const start = Math.floor((request.offset ?? 0) / 16) * 16;
  const final = Math.floor(Math.max(0, response.total - 1) / 16) * 16;
  source(response.offset === Math.min(start, final) &&
    response.items.length === Math.min(16, response.total - response.offset), "Inbox page bounds are invalid");
  const ids = new Set<string>();
  for (const item of response.items) {
    const id = canonicalUuid(item.id);
    const revision = durableCursor(item.revision, request.flow);
    source(!ids.has(id) && revision.sequence <= cursor.sequence &&
      (revision.sequence !== cursor.sequence || revision.digest === cursor.digest), "Inbox item identity or revision is invalid");
    ordinal(item.image_count);
    ids.add(id);
  }
  const lanes = response.next_turn_lanes.flatMap(lane => {
    source(lane.length > 0 && lane.length <= 512, "Inbox order is outside the supported range");
    return lane.map(canonicalUuid);
  });
  source(lanes.length <= response.total && new Set(lanes).size === lanes.length, "Inbox order contains repeated or excess inputs");
});

function worktreeSource(value: Dtos["WorktreeSource"]): string {
  switch (value.kind) {
    case "flow": {
      const flow = flowSource(value.flow);
      return flow.session_id + "/" + flow.instance_id;
    }
    case "session": return canonicalUuid(value.session_id);
    case "project":
      source(/^[a-f0-9]{32}$/.test(value.fingerprint), "Invalid registered Project identity");
      return value.fingerprint;
  }
}
const worktreeDirectory = checked(methods["worktrees.directory"], request => {
  flowSource(request.flow);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(result.locations.length <= 16, "Worktree directory exceeds the inspected range");
  for (const location of result.locations) worktreeSource(location.source);
});
const worktreeRegistry = checked(methods["worktrees.registry"], request => {
  flowSource(request.flow);
  worktreeSource(request.source);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(worktreeSource(request.source) === worktreeSource(result.location.source), "Registry belongs to another worktree location");
  for (const row of result.entries) {
    source(/^[a-f0-9]{64}$/.test(row.observed), "Invalid worktree observation");
    for (const reference of row.references) flowSource(reference);
  }
});
const changeWorktree = checked(methods["worktrees.change"], request => {
  flowSource(request.flow);
  worktreeSource(request.source);
  source(/^[a-f0-9]{64}$/.test(request.observed), "Worktree change requires a displayed observation");
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(worktreeSource(request.source) === worktreeSource(result.source) && request.id === result.id,
    "Worktree change belongs to another record");
});
const readLinks = checked(methods["flow.links"], request => {
  flowSource(request.flow);
  if (request.before != null) canonicalUuid(request.before);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(request.global === result.global && result.inspected <= 8, "Links belongs to another view");
  if (result.next != null) {
    canonicalUuid(result.next);
    source(request.global && (request.before == null || result.next < request.before), "Links did not advance the catalog cursor");
  }
  for (const link of result.links) {
    canonicalUuid(link.id);
    flowSource(link.source);
    if (link.target.kind === "flow") flowSource(link.target.target);
    if (link.target.kind === "session") canonicalUuid(link.target.target);
  }
});
const readSessionAccess = checked(methods["session.access"], request => {
  canonicalUuid(request.session_id);
}, (request, result) => {
  source(sameId(request.session_id, result.session_id), "Session access belongs to another Session");
});
const grantSessionAccess = checked(methods["session.grant_access"], request => {
  canonicalUuid(request.session_id);
  flowSource(request.grantee);
}, (request, result) => {
  source(sameId(request.session_id, result.session_id), "Session access grant belongs to another Session");
});
const revokeSessionAccess = checked(methods["session.revoke_access"], request => {
  canonicalUuid(request.session_id);
  canonicalUuid(request.grant_id);
}, (request, result) => {
  source(sameId(request.session_id, result.session_id) && sameId(request.grant_id, result.grant_id),
    "Session access revocation differs from its original target");
});
const watchDirectory = checked(methods["flow.watch_directory"], request => {
  flowSource(request.flow);
  if (request.after) checkWatchPosition(request.after);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(result.inspected <= 8 && result.owners.length <= result.inspected, "Invalid Watchers directory bounds");
  for (const entry of result.owners) {
    flowSource(entry.owner);
    ordinal(entry.active);
    ordinal(entry.total);
    source(entry.active <= entry.total, "Invalid watcher count");
  }
  if (result.next != null) {
    checkWatchPosition(result.next);
    const previous = request.after;
    source(!previous || result.next.session_id < previous.session_id ||
      (result.next.session_id === previous.session_id && result.next.before != null &&
        (previous.before == null || result.next.before < previous.before)), "Watchers did not advance the directory cursor");
  }
});
function checkWatchPosition(position: Dtos["WatchDirectoryPosition"]): void {
  canonicalUuid(position.session_id);
  if (position.before != null) canonicalUuid(position.before);
}
const readWatchers = checked(methods["flow.watchers"], request => {
  flowSource(request.flow);
  if (request.before != null) canonicalUuid(request.before);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(result.records.length <= 24, "Invalid Watchers page bounds");
  let previous = request.before;
  for (const row of result.records) {
    const id = checkWatcher(row.definition);
    source(previous == null || id < previous, "Watchers are outside the requested range");
    previous = id;
  }
  for (const choice of result.processes) canonicalUuid(choice.source.incarnation);
  source(result.next == null || result.next === result.records.at(-1)?.definition.id, "Invalid watcher continuation");
});
function checkWatcher(definition: Dtos["WatcherDefinition"]): string {
  const { source: target } = definition;
  if (target.kind === "flow") {
    flowSource(target.source);
    if ((target.filter.kind === "answers_except_turn" || target.filter.kind === "turn_completed") && target.filter.turn != null) {
      canonicalUuid(target.filter.turn);
    }
  } else {
    canonicalUuid(target.source.incarnation);
  }
  return canonicalUuid(definition.id);
}
const saveWatcher = checked(methods["flow.save_watcher"], request => {
  flowSource(request.flow);
  const id = checkWatcher(request.replacement);
  if (request.expected != null) source(checkWatcher(request.expected) !== id, "Replacement must have a new watcher identity");
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(result.id === request.replacement.id, "Save belongs to another watcher");
});
const cancelWatcher = checked(methods["flow.cancel_watcher"], request => {
  flowSource(request.flow);
  canonicalUuid(request.id);
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(result.id === request.id, "Cancellation belongs to another watcher");
  durableCursor(result.receipt, request.flow);
});
const inboxHistory = checked(methods["flow.inbox_history"], request => {
  flowSource(request.flow);
  source(request.limit > 0 && request.limit <= 50, "Invalid Inbox History page limit");
  if (request.before != null) {
    sameFlow(request.flow, request.before.flow);
    source(request.side === request.before.side, "Inbox cursor belongs to another direction");
    canonicalUuid(request.before.id);
    durableCursor(request.before.receipt, request.flow);
  }
}, (request, result) => {
  sameFlow(request.flow, result.flow);
  source(request.side === result.side && result.items.length <= request.limit, "Inbox history belongs to another view");
  durableCursor(result.cursor, request.flow);
  for (const item of result.items) { canonicalUuid(item.id); flowSource(item.recipient); }
  if (result.next != null) {
    sameFlow(request.flow, result.next.flow);
    source(result.next.side === request.side && result.next.id === result.items.at(-1)?.id, "Inbox history page returned an invalid continuation");
    durableCursor(result.next.receipt, request.flow);
  }
});
const inboxEdit = checked(methods["flow.inbox_edit"], (request) => {
  flowSource(request.flow);
  historyHead(request.expected_head);
  canonicalUuid(request.request_id);
  canonicalUuid(request.message_id);
  durableCursor(request.expected_revision, request.flow);
  if (request.change.action === "move") {
    const order = request.change.expected_order.map(canonicalUuid);
    source(order.length > 1 && order.length <= 512 && new Set(order).size === order.length &&
      order.includes(canonicalUuid(request.message_id)), "Inbox move requires the original order");
  }
}, (request, response) => {
  sameFlow(request.flow, response.flow);
  source(sameId(request.request_id, response.request_id) && sameId(request.message_id, response.message_id),
    "Inbox reply differs from its original edit");
  source(durableCursor(response.receipt, request.flow).sequence > request.expected_revision.sequence,
    "Inbox edit receipt does not advance the requested revision");
});

/** An immutable Session target; opening and bootstrapping remain explicit commands. */
export class SessionClient {
  readonly id: string;
  readonly #transport: HttpClient;

  constructor(transport: HttpClient, sessionId: string) {
    this.#transport = transport;
    this.id = canonicalUuid(sessionId);
    Object.freeze(this);
  }

  async create(request: Pick<Dtos["CreateSessionRequest"], "title" | "project_root">, options: RequestOptions = {}): Promise<SessionResult<Dtos["SessionView"]>> {
    return Object.freeze({ session_id: this.id, result: await this.#transport.request(create, { ...request, session_id: this.id }, options) });
  }

  async open(options: RequestOptions = {}): Promise<SessionResult<Dtos["SessionView"]>> {
    return Object.freeze({ session_id: this.id, result: await this.#transport.request(open, { session_id: this.id }, options) });
  }

  edit(expected: Dtos["FlowCursor"], change: Dtos["SessionDirectoryChange"], options: RequestOptions = {}): Promise<Dtos["EditSessionResponse"]> {
    return this.#transport.request(editSession, { session_id: this.id, expected_catalog: expected, change }, options);
  }

  async selectDefaultFlow(instanceId: string, options: RequestOptions = {}): Promise<SessionResult<Dtos["SessionView"]>> {
    const flow = flowSource({ session_id: this.id, instance_id: instanceId });
    return Object.freeze({ session_id: this.id, result: await this.#transport.request(selectDefaultFlow, { flow }, options) });
  }

  async flows(request: Pick<Dtos["ListFlowsRequest"], "before" | "limit"> = {}, options: RequestOptions = {}): Promise<SessionResult<Dtos["FlowListPage"]>> {
    const captured = { ...request, session_id: this.id };
    captured.limit = pageLimit(captured.limit, 50);
    const result = await this.#transport.request(flows, captured, options);
    source(sameId(this.id, result.catalog.journal_id), "Flow directory reply belongs to another Session");
    for (const { flow, map } of result.instances) {
      source(sameId(this.id, flow.session_id), "Flow directory entry belongs to another Session");
      if (map?.parent) {
        source(sameId(this.id, map.parent.session_id) && !sameId(flow.instance_id, map.parent.instance_id),
          "Flow directory parent differs from the visible relationship boundary");
      }
    }
    return Object.freeze({ session_id: this.id, result });
  }

  async bootstrap(request: { readonly expected_catalog: DurableCursor }, options: RequestOptions = {}): Promise<SessionResult<Dtos["LaunchFlowResponse"]>> {
    return Object.freeze({ session_id: this.id, result: await this.#transport.request(bootstrap,
      { session_id: this.id, expected_catalog: { ...request.expected_catalog } }, options) });
  }

  flow(instanceId: string): FlowClient {
    return new FlowClient(this.#transport, { session_id: this.id, instance_id: instanceId });
  }
}

/** Source-bound operations over one original Flow, with no client-owned execution state. */
export class FlowClient {
  readonly #address: Readonly<Dtos["FlowAddress"]>;
  readonly #transport: HttpClient;
  readonly #eventContents: "facts" | "receipts";
  readonly approvals: FlowApprovals;
  readonly #historyItems = new WeakMap<Dtos["ConversationItem"], HistoryItemSource>();

  constructor(transport: HttpClient, address: FlowSource, eventContents: "facts" | "receipts" = "facts") {
    this.#transport = transport;
    this.#address = Object.freeze({ ...flowSource(address) });
    this.#eventContents = eventContents;
    this.approvals = new FlowApprovals(transport, this.#address);
    Object.freeze(this);
  }

  get address(): Readonly<FlowSource> { return this.#address; }

  async submit(request: Submit, options: RequestOptions = {}): Promise<FlowResult<Dtos["SubmitFlowResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(submit, { ...request, flow: this.#address }, options) });
  }

  async nudge(request: Submit, options: RequestOptions = {}): Promise<FlowResult<Dtos["SubmitFlowResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(nudge, { ...request, flow: this.#address }, options) });
  }

  async courseCorrect(request: Submit, options: RequestOptions = {}): Promise<FlowResult<Dtos["SubmitFlowResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(courseCorrect, { ...request, flow: this.#address }, options) });
  }

  async redirect(request: Submit, options: RequestOptions = {}): Promise<FlowResult<Dtos["SubmitFlowResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(redirect, { ...request, flow: this.#address }, options) });
  }

  async inputStatus(requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["InputStatusResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(inputStatus, { flow: this.#address, request_id: requestId }, options) });
  }

  async conversation(request: Partial<Conversation> = {}, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationResponse"]>> {
    const captured = { ...request, flow: this.#address, limit: pageLimit(request.limit, 32) };
    const result = await this.#transport.request(conversation, captured, options);
    if (result.state === "ready") {
      const { page } = result;
      for (const item of page.items) {
        const cutoff = item.user_turn;
        if (item.body.kind !== "message" || item.body.role !== "user" || cutoff?.kind !== "before_user_turn") continue;
        this.#historyItems.set(item, {
          head: { ...page.head },
          observed: structuredClone(page.source),
          cutoff: structuredClone(cutoff),
          completed: item.completed_turn?.kind === "after_completed_turn" ? structuredClone(item.completed_turn) : undefined,
        });
      }
    }
    return Object.freeze({ flow: this.address, result });
  }

  async conversationArtifact(request: Dtos["ReadConversationArtifactRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationArtifactResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationArtifact, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async conversationDiff(request: Dtos["ReadConversationDiffRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationDiffResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationDiff, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async conversationLog(request: Dtos["ReadConversationLogRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationLogResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationLog, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async conversationWorkflow(request: Dtos["ReadConversationWorkflowRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationWorkflowResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationWorkflow, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async conversationUsage(request: Dtos["ReadConversationUsageRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationUsageResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationUsage, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async conversationMessage(request: Dtos["ReadConversationMessageRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationMessageResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationMessage, request, options);
    return Object.freeze({flow: this.address, result});
  }

  async recordedMessage(request: Dtos["ReadRecordedMessageRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationMessageResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(recordedMessage, request, options);
    return Object.freeze({flow: this.address, result});
  }

  async conversationImage(request: Dtos["ReadConversationImageRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadConversationImageResponse"]>> {
    sameFlow(this.#address, request.locator.source.flow);
    const result = await this.#transport.request(conversationImage, request, options);
    return Object.freeze({ flow: this.address, result });
  }

  async preview(request: Preview = {}, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadFlowPreviewResponse"]>> {
    const { known } = request;
    const captured = { flow: this.#address, ...(known == null ? {} : { known: { ...known } }) };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(preview, captured, options) });
  }

  async drafts(request: Drafts, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadFlowDraftsResponse"]>> {
    const { head, known } = request;
    const captured = { flow: this.#address, head: { ...head }, ...(known == null ? {} : { known: { ...known } }) };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(drafts, captured, options) });
  }

  async historyBranches(request: HistoryBranches, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryBranchesResponse"]>> {
    const captured = { ...request, flow: this.#address, offset: request.offset ?? 0, limit: pageLimit(request.limit, 100) };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(historyBranches, captured, options) });
  }

  async historyReview(request: HistoryReview, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryReviewResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(historyReview, { ...request, flow: this.#address }, options) });
  }

  async forkSourceReview(request: Dtos["ForkSourceReviewRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ForkSourceReviewResponse"]>> {
    sameFlow(this.#address, request.observed.flow);
    return Object.freeze({ flow: this.address, result: await this.#transport.request(forkSourceReview, request, options) });
  }

  forkReviewAt(item: Dtos["ConversationItem"], displayedHead: Dtos["HistoryHead"],
    boundary: "before" | "after"): Dtos["ForkSourceReviewRequest"] | undefined {
    const captured = this.#revertSource(item, displayedHead);
    const cutoff = boundary === "before" ? captured?.cutoff : captured?.completed;
    if (!captured || !cutoff) return undefined;
    return { observed: structuredClone(captured.observed), expected_head: { ...captured.head }, cutoff: structuredClone(cutoff) };
  }

  async createFork(request: Dtos["CreateForkRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ForkOperationResponse"]>> {
    sameFlow(this.#address, request.review.observed.flow);
    return Object.freeze({ flow: this.address, result: await this.#transport.request(forkCreate, request, options) });
  }

  async forkStatus(operation_id: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["ForkOperationResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(forkStatus, { source: this.#address, operation_id }, options) });
  }

  canRevert(item: Dtos["ConversationItem"], displayedHead: Dtos["HistoryHead"]): boolean {
    return this.#revertSource(item, displayedHead) !== undefined;
  }

  historyReviewAt(item: Dtos["ConversationItem"], displayedHead: Dtos["HistoryHead"], selection: HistoryRevert,
    options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryReviewResponse"]>> {
    const captured = this.#revertSource(item, displayedHead);
    if (captured === undefined)
      return Promise.reject(new ClientError("request", "User message is outside the displayed conversation head", "not_sent"));
    return this.historyReview({
      request_id: selection.request_id,
      expected_head: captured.head,
      target: { kind: "revert", branch: selection.branch, observed: captured.observed, cutoff: captured.cutoff },
    }, options);
  }

  #revertSource(item: Dtos["ConversationItem"], displayedHead: Dtos["HistoryHead"]): HistoryItemSource | undefined {
    const captured = this.#historyItems.get(item);
    if (captured === undefined || captured.head.version !== displayedHead.version) return undefined;
    try { return sameId(captured.head.branch, displayedHead.branch) ? captured : undefined; }
    catch { return undefined; }
  }

  async historyBegin(reviewed: Dtos["HistoryOperationRequest"], options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryOperationRecord"]>> {
    try { sameFlow(this.address, reviewed.flow); }
    catch { throw new ClientError("request", "Reviewed operation belongs to another Flow", "not_sent"); }
    return Object.freeze({ flow: this.address, result: await this.#transport.request(historyBegin, reviewed, options) });
  }

  async historyStatus(requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryStatusResponse"]>> {
    const request = { flow: this.#address, request_id: requestId };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(historyStatus, request, options) });
  }

  async releaseHistoryHold(observed: Omit<Dtos["HistorySource"], "flow">, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryHoldReleaseResponse"]>> {
    return Object.freeze({ flow: this.address,
      result: await this.#transport.request(releaseHistoryHold, { ...observed, flow: this.#address }, options) });
  }

  async startQuestion(input: StartQuestion, options: RequestOptions = {}): Promise<FlowResult<Dtos["StartQuestionResponse"]>> {
    const { question_id, request_id, ...params } = input;
    const identity = { source: this.#address, question_id, request_id };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(startQuestion, { ...params, identity }, options),
    });
  }

  async questionStatus(input: QuestionStatus, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionStatusResponse"]>> {
    const { question_id, request_id, owner_generation } = input;
    const identity = { source: this.#address, question_id, request_id };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionStatus, { owner_generation: owner_generation ?? null, identity }, options),
    });
  }

  async questionTranscript(input: QuestionTranscript, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadQuestionTranscriptResponse"]>> {
    const { question_id, request_id, ...params } = input;
    const identity = { source: this.#address, question_id, request_id };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionTranscript, { ...params, identity }, options),
    });
  }

  async questionImage(input: QuestionImage, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadQuestionImageResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...part } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    const result = await this.#transport.request(questionImage, { locator: { ...part, question } }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async questionObserve(input: QuestionObservation, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadQuestionObservationResponse"]>> {
    const { question_id, request_id, known, ...params } = input;
    const identity = { source: this.#address, question_id, request_id };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionObserve, { page: { ...params, identity }, known: known ?? null }, options),
    });
  }

  async questionFollowup(input: QuestionFollowup, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionFollowupResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionFollowup, { ...params, question }, options),
    });
  }

  async questionFollowupStatus(input: QuestionFollowupStatus, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionFollowupStatusResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, followup_request_id } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionFollowupStatus, { question, followup_request_id }, options),
    });
  }

  async questionExecution(input: QuestionExecution, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionExecutionResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, stop_request_id } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionExecution, { question, stop_request_id: stop_request_id ?? null }, options),
    });
  }

  async questionStop(input: QuestionStop, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionStopResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionStop, { ...params, question }, options),
    });
  }

  async questionDiscard(input: QuestionDiscard, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionDiscardResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionDiscard, { ...params, question }, options),
    });
  }

  async questionDiscardStatus(input: QuestionDiscardStatus, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionDiscardResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, discard_request_id } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionDiscardStatus, { question, discard_request_id }, options),
    });
  }

  async questionRefresh(input: QuestionRefresh, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionRefreshResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionRefresh, { ...params, question }, options),
    });
  }

  async questionRefreshStatus(input: QuestionRefreshStatus, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionRefreshStatusResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, refresh_request_id } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionRefreshStatus, { question, refresh_request_id }, options),
    });
  }

  async questionKeep(input: QuestionKeep, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionKeepResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionKeep, { ...params, question }, options),
    });
  }

  async questionKeepStatus(input: QuestionKeepStatus, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionKeepResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, keep_request_id } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionKeepStatus, { question, keep_request_id }, options),
    });
  }

  async questionKeepInstalled(input: QuestionKeepInstalled, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionKeepResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionKeepInstalled, { ...params, question }, options),
    });
  }

  async questionModelCheck(input: QuestionModelCheck, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionModelCheckResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, ...params } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionModelCheck, { ...params, question }, options),
    });
  }

  async questionModelOptions(input: QuestionModelOptions, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionModelOptionsResponse"]>> {
    const { question: owner, ...params } = input;
    const question = owner ? { identity: { source: this.#address, question_id: owner.question_id, request_id: owner.request_id },
      owner_generation: owner.owner_generation, host_generation: owner.host_generation } : null;
    return Object.freeze({
      flow: this.address, result: await this.#transport.request(questionModelOptions, { ...params, flow: this.#address, question }, options),
    });
  }

  async promptSuggestion(head: Dtos["HistoryHead"], options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowPromptSuggestionResponse"]>> {
    return Object.freeze({
      flow: this.address,
      result: await this.#transport.request(flowPromptSuggestion, { flow: this.#address, head }, options),
    });
  }

  async questionPromptSuggestion(input: QuestionPromptSuggestion, options: RequestOptions = {}): Promise<FlowResult<Dtos["QuestionPromptSuggestionResponse"]>> {
    const { question_id, request_id, owner_generation, host_generation, observed } = input;
    const question = { identity: { source: this.#address, question_id, request_id }, owner_generation, host_generation };
    return Object.freeze({
      flow: this.address,
      result: await this.#transport.request(questionPromptSuggestion, { question, observed }, options),
    });
  }

  async historyRecoverInput(applied: Dtos["HistoryOperationRecord"], input: string,
    options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryRecoveredInput"]>> {
    const { request, status } = applied;
    if (status.state !== "applied" || request.target.kind !== "revert" ||
      request.target.cutoff.kind !== "before_user_turn")
      throw new ClientError("request", "Input recovery requires an applied User Revert", "not_sent");
    const appliedReceipt = { ...status.receipt };
    try {
      historyRecord({ flow: this.#address, request_id: request.request_id }, applied);
    } catch {
      throw new ClientError("request", "History recovery belongs to another Flow or source", "not_sent");
    }
    const result = await this.#transport.request(historyRecoverInput, {
      flow: this.#address, request_id: request.request_id, input, applied_head: { ...status.head },
    }, options);
    withinHistory(result.acceptance, appliedReceipt);
    return Object.freeze({ flow: this.address, result });
  }

  historyStop(requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryOperationRecord"]>> {
    return this.#historyAction("stop", requestId, options);
  }

  historyApply(requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryOperationRecord"]>> {
    return this.#historyAction("apply", requestId, options);
  }

  historyAbort(requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["HistoryOperationRecord"]>> {
    return this.#historyAction("abort", requestId, options);
  }

  async #historyAction(action: keyof typeof historyActions, requestId: string, options: RequestOptions): Promise<FlowResult<Dtos["HistoryOperationRecord"]>> {
    const request = { flow: this.#address, request_id: requestId };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(historyActions[action], request, options) });
  }

  async composer(request: Pick<Dtos["FlowComposerRequest"], "model" | "reasoning" | "catalog_query"> = {}, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowComposerResponse"]>> {
    const result = await this.#transport.request(composer, { ...request, flow: this.#address }, options);
    sameFlow(this.#address, result.flow);
    return Object.freeze({ flow: this.address, result });
  }

  async setComposerPreference(request: Omit<Dtos["SetComposerPreferenceRequest"], "flow">,
    options: RequestOptions = {}): Promise<FlowResult<Dtos["ComposerPreferenceResponse"]>> {
    const result = await this.#transport.request(setComposerPreference, { ...request, flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async prepareComposer(options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowComposerResponse"]>> {
    const result = await this.#transport.request(prepareComposer, { flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async composerPreferenceStatus(requestId: string,
    options: RequestOptions = {}): Promise<FlowResult<Dtos["ComposerPreferenceResponse"]>> {
    const result = await this.#transport.request(composerPreferenceStatus, { flow: this.#address, request_id: requestId }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async inbox(offset = 0, options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadFlowInboxResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(inboxPage, { flow: this.#address, offset }, options) });
  }

  async worktreeDirectory(after?: Dtos["WorktreeScanCursor"], options: RequestOptions = {}): Promise<Dtos["WorktreeDirectoryPage"]> {
    return this.#transport.request(worktreeDirectory, { flow: this.#address, ...(after === undefined ? {} : { after }) }, options);
  }

  async worktreeRegistry(source: Dtos["WorktreeSource"], options: RequestOptions = {}): Promise<Dtos["WorktreeRegistryView"]> {
    return this.#transport.request(worktreeRegistry, { flow: this.#address, source }, options);
  }

  async changeWorktree(request: Pick<Dtos["ChangeWorktree"], "source" | "id" | "observed" | "change">, options: RequestOptions = {}): Promise<Dtos["WorktreeChangeResponse"]> {
    return this.#transport.request(changeWorktree, { ...request, flow: this.#address }, options);
  }

  async links(global: boolean, before?: string, options: RequestOptions = {}): Promise<Dtos["LinksPage"]> {
    return this.#transport.request(readLinks, { flow: this.#address, global, ...(before === undefined ? {} : { before }) }, options);
  }

  async sessionAccess(options: RequestOptions = {}): Promise<Dtos["ReadSessionAccessResponse"]> {
    return this.#transport.request(readSessionAccess, { session_id: this.#address.session_id }, options);
  }

  async grantSessionAccess(
    target: Dtos["SessionAccessTarget"],
    actions: Dtos["FlowAccessAction"][],
    options: RequestOptions = {},
  ): Promise<Dtos["GrantSessionAccessResponse"]> {
    return this.#transport.request(grantSessionAccess, {
      session_id: this.#address.session_id,
      grantee: this.#address,
      target,
      actions,
    }, options);
  }

  async revokeSessionAccess(grantId: string, options: RequestOptions = {}): Promise<Dtos["RevokeSessionAccessResponse"]> {
    return this.#transport.request(revokeSessionAccess, {
      session_id: this.#address.session_id,
      grant_id: grantId,
    }, options);
  }

  async watchDirectory(after?: Dtos["WatchDirectoryPosition"], options: RequestOptions = {}): Promise<Dtos["WatchDirectoryPage"]> {
    return this.#transport.request(watchDirectory, { flow: this.#address, ...(after === undefined ? {} : { after }) }, options);
  }

  async watchers(before?: string, options: RequestOptions = {}): Promise<Dtos["FlowWatchersPage"]> {
    return this.#transport.request(readWatchers, { flow: this.#address, ...(before === undefined ? {} : { before }) }, options);
  }

  async saveWatcher(request: Pick<Dtos["SaveWatcherRequest"], "expected" | "replacement">, options: RequestOptions = {}): Promise<Dtos["SaveWatcherResponse"]> {
    return this.#transport.request(saveWatcher, { ...request, flow: this.#address }, options);
  }

  async cancelWatcher(id: string, options: RequestOptions = {}): Promise<Dtos["CancelWatcherResponse"]> {
    return this.#transport.request(cancelWatcher, { flow: this.#address, id }, options);
  }

  async inboxHistory(request: Omit<Dtos["ReadInboxHistory"], "flow">, options: RequestOptions = {}): Promise<FlowResult<Dtos["InboxHistoryView"]>> {
    const result = await this.#transport.request(inboxHistory, { ...request, flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async suggestion(head: Dtos["HistoryHead"], action: Dtos["FlowSuggestionAction"], options: RequestOptions = {}): Promise<Dtos["FlowSuggestionResponse"]> {
    return this.#transport.request(flowSuggestion, {flow:this.#address, head, action}, options);
  }

  async startManualCompact(head: Dtos["HistoryHead"], revision: string, requestId: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["StartManualCompactResponse"]>> {
    const result = await this.#transport.request(compactStart, { flow:this.#address, head, expected_revision:revision, request_id:requestId }, options);
    return Object.freeze({ flow:this.address, result });
  }

  async interactions(head: Dtos["HistoryHead"], options: RequestOptions = {}): Promise<FlowResult<Dtos["ReadFlowInteractionsResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(interactions, { flow: this.#address, head }, options) });
  }

  async replyInteraction(operation: InteractionOperation, reply: Dtos["FlowInteractionReply"],
    options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowInteractionReplyResponse"]>> {
    const request = { operation: { ...operation, flow: this.#address }, reply };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(replyInteraction, request, options) });
  }

  async interactionStatus(operation: InteractionOperation, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowInteractionReplyResponse"]>> {
    const request = { ...operation, flow: this.#address };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(interactionStatus, request, options) });
  }

  async compactResult(operation: InteractionOperation, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowCompactResultResponse"]>> {
    const request = { ...operation, flow: this.#address };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(compactResult, request, options) });
  }

  async editInbox(request: Omit<Dtos["EditFlowInboxRequest"], "flow">, options: RequestOptions = {}): Promise<FlowResult<Dtos["EditFlowInboxResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(inboxEdit, { ...request, flow: this.#address }, options) });
  }

  async control(request: Control, options: RequestOptions = {}): Promise<FlowResult<Dtos["ControlFlowResponse"]>> {
    return Object.freeze({ flow: this.address, result: await this.#transport.request(control, { ...request, flow: this.#address }, options) });
  }

  async browseMcp(request: Omit<Dtos["BrowseMcpRequest"], "flow">, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.mcp_browse"], { ...request, flow: this.#address }, options);
    sameFlow(this.#address, result.flow);
    source(result.target.kind === request.target.kind && result.rows.kind === request.target.kind &&
      result.query === request.query && result.offset === request.offset &&
      (result.target.kind !== "entries" || (request.target.kind === "entries" &&
        result.target.server === request.target.server && result.target.listing === request.target.listing)),
      "MCP catalog belongs to another server or selection");
    const count = result.rows.kind === "servers" ? result.rows.servers.length : result.rows.entries.length;
    source(count === Math.min(48, Math.max(0, result.total - result.offset)), "Incomplete MCP catalog page");
    return result;
  }

  async autoNameSession(expected: Dtos["FlowCursor"], options: RequestOptions = {}) {
    journalCursor(expected, this.#address.session_id);
    const result = await this.#transport.request(methods["session.auto_name"], {
      flow: this.#address, expected_catalog: expected,
    }, { timeoutMs: 75_000, ...options });
    source(result.kind === "updated", "Session naming did not return a catalog update");
    sessionView(this.#address.session_id, result.view);
    source(result.view.title != null && result.view.catalog.sequence >= expected.sequence, "Invalid Session naming receipt");
    return result;
  }

  async projectStorage(options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.project_storage"], {flow: this.#address}, options);
    sameFlow(this.#address, result.flow);
    return result;
  }

  imagePaths(prefix: string, options: RequestOptions = {}) {
    return this.#completePath("flow.image_paths", prefix, options);
  }

  pathCompletions(prefix: string, options: RequestOptions = {}) {
    return this.#completePath("flow.path_completions", prefix, options);
  }

  async #completePath(method: "flow.path_completions" | "flow.image_paths", prefix: string, options: RequestOptions) {
    source(!/\p{Cc}/u.test(prefix) && new TextEncoder().encode(prefix).length <= 4096, "Invalid path prefix");
    const result = await this.#transport.request(methods[method], {flow: this.#address, prefix}, options);
    sameFlow(this.#address, result.flow);
    source(result.prefix === prefix && result.entries.length <= 32 && (!result.unavailable || !result.entries.length),
      "Paths belong to another query");
    const names = new Set<string>();
    const basename = prefix.slice(Math.max(prefix.lastIndexOf("/"), prefix.lastIndexOf("\\")) + 1);
    for (const {name} of result.entries) {
      source(!!name && !name.startsWith(".") && !/[/\\\p{Cc}]/u.test(name) &&
        name.slice(0, basename.length).toLowerCase() === basename.toLowerCase() && !names.has(name), "Invalid path completion");
      names.add(name);
    }
    return result;
  }

  async commandCompletions(prefix: string, options: RequestOptions = {}) {
    source(!/[\s/\p{Cc}]/u.test(prefix) && new TextEncoder().encode(prefix).length <= 255, "Invalid command prefix");
    const result = await this.#transport.request(methods["flow.command_completions"], {flow: this.#address, prefix}, options);
    sameFlow(this.#address, result.flow);
    source(result.prefix === prefix && result.commands.length <= 32, "Command completions belong to another query");
    const names = new Set<string>();
    for (const {name} of result.commands) {
      source(!!name && !/[\s/\p{Cc}]/u.test(name) && name.toLowerCase().startsWith(prefix.toLowerCase()) && !names.has(name), "Invalid command completion");
      names.add(name);
    }
    return result.commands;
  }

  async setProjectStorage(observed: Dtos["ProjectStorageSetting"], scope: Dtos["ProjectStorageScope"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.project_storage.set"], {
      flow: this.#address, binding: observed.binding, expected: observed.new_session_scope, scope,
    }, options);
    sameFlow(this.#address, result.flow);
    source(result.project?.binding === observed.binding && result.project.new_session_scope === scope,
      "Storage receipt belongs to another project or change");
    return result;
  }

  async testModelDraft(draft: Omit<Dtos["ModelProbeRequest"], "flow" | "request_id">, options: RequestOptions = {}) {
    const request_id = crypto.randomUUID();
    const result = await this.#transport.request(methods["flow.model_test"], { ...draft, flow: this.#address, request_id },
      { timeoutMs: 75_000, ...options });
    sameFlow(this.#address, result.flow);
    source(result.request_id === request_id && result.scope === draft.scope && result.revision === draft.revision,
      "Model test belongs to another draft");
    return result;
  }

  async terminals(offset = 0, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.terminals"], { flow: this.#address, offset }, options);
    sameFlow(this.#address, result.flow);
    source(result.offset === offset && result.tasks.length === Math.min(32, Math.max(0, result.total - offset)) &&
      new Set(result.tasks.map(t => canonicalUuid(t.id))).size === result.tasks.length, "Unexpected terminal directory");
    return result;
  }

  async terminalScreen(id: string, top = 0, left = 0, known?: string, options: RequestOptions = {}) {
    const task = canonicalUuid(id);
    const frame = await this.#transport.request(methods["flow.terminal_screen"],
      { flow: this.#address, task, top, left, known: known ?? null }, options);
    sameFlow(this.#address, frame.flow);
    const width = Math.min(160, frame.cols - frame.left);
    source(canonicalUuid(frame.task.id) === task && frame.top === Math.min(top, Math.max(0, frame.rows - 1)) &&
      frame.left === Math.min(left, Math.max(0, frame.cols - 1)) &&
      (frame.lines == null ? frame.revision === known : frame.lines.length === Math.min(64, frame.rows - frame.top) &&
        frame.lines.every(line => line.reduce((n, run) => n + run.columns, 0) <= width)),
      "Terminal screen belongs to another source or viewport");
    return frame;
  }

  async resizeTerminal(id: string, rows: number, cols: number, options: RequestOptions = {}) {
    const task = canonicalUuid(id);
    const receipt = await this.#transport.request(methods["flow.terminal_resize"], { flow: this.#address, task, rows, cols }, options);
    sameFlow(this.#address, receipt.flow);
    source(canonicalUuid(receipt.task) === task && receipt.rows === rows && receipt.cols === cols, "Unexpected terminal resize receipt");
  }

  /** Operator tokens only. The daemon refuses the request for a paired device. */
  async stopTerminal(id: string, options: RequestOptions = {}) {
    const task = canonicalUuid(id);
    const receipt = await this.#transport.request(methods["flow.terminal_stop"], { flow: this.#address, task }, options);
    sameFlow(this.#address, receipt.flow);
    source(canonicalUuid(receipt.task) === task, "Terminal stop belongs to another task");
    return receipt.outcome;
  }

  /** The timers the Flow has recorded: scheduled first by due time, then finished ones, at most 64. Operator tokens only. */
  async timers(options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.timers"], { flow: this.#address }, options);
    sameFlow(this.#address, result.flow);
    source(result.timers.length <= Math.min(64, result.total) &&
      new Set(result.timers.map(timer => canonicalUuid(timer.id))).size === result.timers.length, "Unexpected timer list");
    return result;
  }

  /**
   * One chunk of a file that image.generate, audio.generate or video.generate saved for this Flow, at most 1 MiB.
   * `name` is the file name in the tool result. Operator tokens only.
   */
  async media(name: string, offset = 0, length = 0, options: RequestOptions = {}) {
    source(/^[0-9a-f]{32}\.[a-z0-9]{2,4}$/.test(name), "Invalid media file name");
    source(Number.isSafeInteger(offset) && offset >= 0 && Number.isSafeInteger(length) && length >= 0 && length <= 1024 * 1024,
      "Invalid media range");
    const chunk = await this.#transport.request(methods["flow.media"], { flow: this.#address, name, offset, length }, options);
    sameFlow(this.#address, chunk.flow);
    source(chunk.name === name && Number.isSafeInteger(chunk.size) && chunk.size >= 0 &&
      chunk.offset === Math.min(offset, chunk.size) && chunk.data_base64.length <= Math.ceil(1024 * 1024 / 3) * 4,
      "Media chunk belongs to another file");
    return chunk;
  }

  /** Read one pushed `preview.push` block referenced in this Flow's conversation. */
  async previewBlock(projectId: string, topicId: string, blockId: string, options: RequestOptions = {}) {
    const valid = /^[A-Za-z0-9_-]{1,128}$/;
    source(valid.test(projectId) && valid.test(topicId) && valid.test(blockId), "Invalid preview artifact reference");
    const response = await this.#transport.request(
      methods["flow.preview_block"],
      { flow: this.#address, project_id: projectId, topic_id: topicId, block_id: blockId },
      options,
    );
    sameFlow(this.#address, response.flow);
    source(
      response.project_id === projectId && response.topic_id === topicId && response.block.id === blockId,
      "Preview block belongs to another artifact",
    );
    return response;
  }

  async previewInteract(
    request: {
      projectId: string;
      topicId: string;
      blockId: string;
      interactionToken: string;
      action: string;
      payload?: Readonly<Record<string, JsonValue>>;
      requestId?: string;
    },
    options: RequestOptions = {},
  ) {
    const valid = /^[A-Za-z0-9_-]{1,128}$/;
    const validAction = /^[a-z][a-z0-9_-]{0,63}$/;
    source(
      valid.test(request.projectId) && valid.test(request.topicId) && valid.test(request.blockId),
      "Invalid preview artifact reference",
    );
    source(validAction.test(request.action), "Invalid preview interaction action");
    source(
      typeof request.interactionToken === "string" && request.interactionToken.trim().length > 0,
      "Missing preview interaction token",
    );
    const requestId = request.requestId ? canonicalUuid(request.requestId) : crypto.randomUUID();
    const response = await this.#transport.request(
      methods["flow.preview_interact"],
      {
        flow: this.#address,
        project_id: request.projectId,
        topic_id: request.topicId,
        block_id: request.blockId,
        interaction_token: request.interactionToken,
        action: request.action,
        payload: request.payload ?? {},
        request_id: requestId,
      },
      options,
    );
    sameFlow(this.#address, response.flow);
    source(canonicalUuid(response.request_id) === requestId, "Preview interaction receipt belongs to another request");
    return response;
  }

  /** Operator tokens only. */
  async cancelTimer(id: string, options: RequestOptions = {}) {
    const timer = canonicalUuid(id);
    const receipt = await this.#transport.request(methods["flow.cancel_timer"], { flow: this.#address, id: timer }, options);
    sameFlow(this.#address, receipt.flow);
    source(canonicalUuid(receipt.id) === timer, "Cancellation belongs to another timer");
    durableCursor(receipt.receipt, this.#address);
    return receipt;
  }

  async providers(query = "", offset = 0, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.providers"], {flow:this.#address, query, offset}, options);
    sameFlow(this.#address, result.flow);
    source(result.query === query && result.offset === offset && result.rows.length === Math.min(48, Math.max(0, result.total - offset)),
      "Provider catalog belongs to another page");
    return result;
  }

  #checkProviderLogin(scope: string, receipt: Dtos["ProviderLoginReceipt"]) {
    sameFlow(this.#address, receipt.source.flow);
    source(receipt.source.scope === scope, "Sign-in belongs to another configuration");
    const status = receipt.attempt?.status;
    if (status?.state === "waiting") {
      const url = new URL(status.authorization_url);
      source(url.origin === "https://auth.openai.com" && url.pathname === "/oauth/authorize" && !url.username && !url.password &&
        url.searchParams.get("redirect_uri") === "http://localhost:1455/auth/callback" && url.searchParams.get("code_challenge_method") === "S256",
        "Unexpected account authorization endpoint");
    }
    return receipt;
  }

  async startProviderLogin(scope:string, request_id:string, name:string, options:RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.provider_login"], {source:{flow:this.#address,scope}, request_id,name},options);
    source(result.attempt?.request_id === request_id && result.attempt.name === name, "Sign-in belongs to another request");
    return this.#checkProviderLogin(scope,result);
  }

  async providerLoginStatus(scope:string, options:RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.provider_login_status"], {flow:this.#address,scope},options);
    return this.#checkProviderLogin(scope,result);
  }

  async manageProviderAccount(scope: string, row: Dtos["ProviderRow"], action: Dtos["AccountAction"], options: RequestOptions = {}) {
    const account = row.account;
    if (row.source !== "sign_in" || !account) throw new Error("Select a signed-in account first");
    const request = {flow:this.#address, scope, id:account.id, revision:account.revision, action};
    const result = await this.#transport.request(methods["flow.provider_account"], request, {timeoutMs:75_000,...options});
    const reply = result.request;
    sameFlow(this.#address, reply.flow);
    source(reply.scope === scope && reply.id === request.id && reply.revision === request.revision && reply.action === action &&
      (result.refreshed_models != null) === (action === "refresh"), "Account receipt belongs to another operation");
    return result;
  }

  async testProvider(scope: string, revision: string, name: string, draft: Dtos["ProviderDraft"], options: RequestOptions = {}) {
    const request_id = crypto.randomUUID();
    const result = await this.#transport.request(methods["flow.provider_test"], {flow:this.#address, scope, revision, name, request_id, draft},
      {timeoutMs:25_000, ...options});
    sameFlow(this.#address, result.flow);
    source(result.request_id === request_id && result.scope === scope && result.revision === revision, "Provider test belongs to another draft");
    return result;
  }

  async editProvider(scope: string, revision: string, name: string, change: Dtos["ProviderChange"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.provider_edit"], {flow:this.#address, scope, revision, name, change}, options);
    sameFlow(this.#address, result.flow);
    source(result.scope === scope && result.observed_revision === revision && result.name === name, "Provider receipt belongs to another edit");
    return result;
  }

  async modelDefinitions(section: Dtos["DefinitionSection"], query = "", offset = 0, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.model_definitions"], {flow:this.#address, section, query, offset}, options);
    sameFlow(this.#address, result.flow);
    source(result.section === section && result.query === query && result.offset === offset &&
      result.rows.length === Math.min(48, Math.max(0,result.total - offset)) &&
      result.rows.every(row => (row.options != null) === (section === "models")), "Model definitions belong to another page");
    return result;
  }

  async editModelDefinition(scope: string, revision: string, change: Dtos["ModelDefinitionChange"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.model_definition_edit"], {flow:this.#address, scope, revision, change}, options);
    sameFlow(this.#address, result.flow);
    source(result.scope === scope && result.observed_revision === revision && result.name === change.name, "Model definition receipt belongs to another edit");
    return result;
  }

  /** The `[media.*]` settings. Operator tokens only. A stored plain key is reported as `has_api_key`, never as a value. */
  async mediaSettings(options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.media_settings"], {flow:this.#address}, options);
    sameFlow(this.#address, result.flow);
    source(result.sections.length === 3 && (["image", "audio", "video"] as const).every((kind, i) => result.sections[i]?.kind === kind),
      "Media settings belong to another page");
    return result;
  }

  async editMediaSettings(scope: string, revision: string, change: Dtos["MediaChange"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.media_settings_edit"], {flow:this.#address, scope, revision, change}, options);
    sameFlow(this.#address, result.flow);
    source(result.scope === scope && result.kind === change.kind, "Media settings receipt belongs to another change");
    return result;
  }

  async mcpConfig(query = "", offset = 0, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.mcp_config"], {flow:this.#address, query, offset}, options);
    sameFlow(this.#address, result.flow);
    source(result.query === query && result.offset === offset && result.rows.length === Math.min(48, Math.max(0, result.total - offset)),
      "MCP settings belong to another page");
    return result;
  }

  async testMcp(scope: string, name: string, revision: string, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.mcp_test"], {flow:this.#address, scope, name, revision}, options);
    sameFlow(this.#address, result.flow);
    source(result.scope === scope && result.name === name && result.revision === revision, "MCP test belongs to another registration");
    return result;
  }

  async editMcpConfig(scope: string, original: string, revision: string | null, change: Dtos["McpConfigChange"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.mcp_config_edit"], {
      flow:this.#address, scope, original, expected_revision:revision, change,
    }, options);
    sameFlow(this.#address, result.flow);
    source(result.scope === scope && result.original === original && (result.name ?? null) ===
      (change.kind === "remove" ? null : change.kind === "save" ? change.name : original), "MCP settings receipt belongs to another change");
    return result;
  }

  async reloadMcp(options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.mcp_reload"], { flow: this.#address }, options);
    sameFlow(this.#address, result.flow);
    return result;
  }

  async knowledge(request: Pick<Dtos["FlowKnowledgeRequest"], "query" | "offset" | "section" | "selected" | "history_offset" | "related_offset">, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.knowledge"], { ...request, flow: this.#address }, options);
    sameFlow(this.#address, result.flow);
    source(result.section === request.section && result.query === request.query && result.offset === request.offset &&
      (result.selected ?? null) === (request.selected ?? null), "Knowledge page belongs to another selection");
    if (result.confession) source(result.section === "confessions" && result.selected === result.confession.id, "Unexpected confession record");
    if (result.rule_source) source(result.section === "rules" && result.selected != null, "Unexpected rule source");
    const related = result.confession?.related;
    if (related) source(related.offset === (request.related_offset ?? 0) && related.rows.length === Math.min(24, Math.max(0, related.total - related.offset)), "Related entries belong to another page");
    if (result.history) source(result.confession != null && request.history_offset === result.history.offset, "Unexpected confession history");
    return result;
  }

  async organizeKnowledge(store: string, offset: number, query:string, action: Dtos["KnowledgeOrganizationAction"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.knowledge_organize"], {flow:this.#address,store,offset,query,action}, options);
    sameFlow(this.#address, result.flow);
    source(result.store === store && result.offset === offset && result.query === query && (action.kind === "inspect" || (action.kind === "generate" ? result.request === action.request : result.revision === action.revision)), "Organization receipt belongs to another review");
    if (result.outcome.kind === "review") source(result.outcome.rows.length === Math.min(25, Math.max(0, result.outcome.matches - offset)), "Incomplete organization page");
    return result;
  }

  async editKnowledge(store: string, change: Dtos["KnowledgeChange"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.knowledge_edit"], { flow: this.#address, store, change }, options);
    sameFlow(this.#address, result.flow);
    source(result.store === store && (change.kind === "reload_rules" ? result.id == null && result.revision == null
      : result.id === change.id && result.revision === change.revision + 1), "Knowledge receipt belongs to another change");
    return result;
  }

  async searchHistory(query: string, scope: Dtos["SearchHistoryScope"], options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.history_search"], { flow: this.#address, query, scope }, options);
    sameFlow(this.#address, result.flow);
    source(result.query === query && result.scope === scope, "History search reply belongs to another query");
    return result;
  }

  async goalPanel(requestId?: string, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["flow.goal_panel"], { flow: this.#address, request_id: requestId ?? null }, options);
    sameFlow(this.#address, result.flow);
    historyHead(result.head);
    source(result.committed_request == null || result.committed_request === requestId, "Goal panel has a different receipt");
    return result;
  }

  async editGoal(request: Dtos["FlowGoalEdit"], options: RequestOptions = {}) {
    sameFlow(this.#address, request.flow);
    const result = await this.#transport.request(methods["flow.goal_edit"], request, options);
    sameFlow(this.#address, result.flow);
    source(result.committed_request === request.request_id, "Goal edit has a different receipt");
    return result;
  }

  async overview(options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowOverviewResponse"]>> {
    const result = await this.#transport.request(overview, { flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async overviewResources(options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowOverviewResourcesResponse"]>> {
    const result = await this.#transport.request(overviewResources, { flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async workspace(options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowWorkspaceDetails"]>> {
    const result = await this.#transport.request(workspace, { flow: this.#address }, options);
    return Object.freeze({ flow: this.address, result });
  }

  async execution(requestId?: string, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowExecutionResponse"]>> {
    const request = { flow: this.#address, ...(requestId === undefined ? {} : { request_id: requestId }) };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(execution, request, options) });
  }

  /** Read the original final-answer publication page, retaining opaque message bodies. */
  async output(request: Output = {}, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowOutputPage"]>> {
    const captured = { ...request, flow: this.#address };
    captured.limit = pageLimit(captured.limit, 50);
    return Object.freeze({ flow: this.address, result: await this.#transport.request(output, captured, options) });
  }

  async outputDetail(request: Detail, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowOutputDetail"]>> {
    const { expected_receipt, ...content } = request;
    const captured = { ...content, flow: this.#address,
      ...(expected_receipt === undefined ? {} : { expected_receipt: expected_receipt === null ? null : { ...expected_receipt } }) };
    return Object.freeze({ flow: this.address, result: await this.#transport.request(detail, captured, options) });
  }

  async events(request: Events = {}, options: RequestOptions = {}): Promise<FlowResult<Dtos["FlowEventPage"]>> {
    const { after, ...content } = request;
    const captured = { ...content, flow: this.#address, limit: pageLimit(content.limit, 128),
      ...(after === undefined ? {} : { after: after === null ? null : { ...after } }) };
    const method = this.#eventContents === "receipts" ? receiptEvents : events;
    return Object.freeze({ flow: this.address, result: await this.#transport.request(method, captured, options) });
  }

  async observeEvents(request: { readonly after?: DurableCursor | null } = {}, options: RequestOptions = {}): Promise<FlowEventSubscription<Dtos["FlowEventBatch"]>> {
    const after = request.after;
    const stream = this.#eventContents === "receipts" ? receiptStream : eventStream;
    return this.#transport.subscribeFlowEvents(stream,
      { flow: this.address, ...(after == null ? {} : { after }) }, options);
  }
}

function sameHistoricalSession(a: Dtos["HistoricalSession"], b: Dtos["HistoricalSession"]) {
  return a.kind === b.kind && a.session === b.session && (a.kind !== "archive" || (b.kind === "archive" && (a.instance ?? null) === (b.instance ?? null)));
}
function samePartition(a: Dtos["HistoryPartition"], b: Dtos["HistoryPartition"]) {
  return a.kind === b.kind && (a.kind !== "agent" || (b.kind === "agent" && a.owner === b.owner)) &&
    (a.kind !== "spawned_run" || (b.kind === "spawned_run" && a.run_id === b.run_id));
}

/** Portable entry points retain explicit targets and caller-owned business request IDs. */
function managementProfile(view: Dtos["ManagementProfileView"]): void {
  const id = canonicalUuid(view.profile.profile_id);
  journalCursor(view.profile.cursor, id);
  const binding = view.profile.management;
  if (!binding) return;
  canonicalUuid(binding.session.id);
  const identities = new Set<string>();
  for (const grant of binding.grants) {
    const identity = canonicalUuid(grant.id);
    source(!identities.has(identity), "Management returned a repeated grant");
    identities.add(identity);
    flowSource(grant.grantee);
    source(grant.grantee.session_id === binding.session.id, "Management grant belongs to another Session");
    if (grant.target.kind === "flow") flowSource(grant.target.target);
    if (grant.target.kind === "session") canonicalUuid(grant.target.target);
  }
}

export class AtmanClient {
  readonly #transport: HttpClient;

  constructor(transport: HttpClient) { this.#transport = transport; }

  capabilities(options: RequestOptions = {}) { return this.#transport.capabilities(options); }

  gitCoAuthor(options: RequestOptions = {}): Promise<Dtos["GitCoAuthorSetting"]> {
    return this.#transport.request(methods["settings.git_co_author"], {}, options);
  }

  setGitCoAuthor(enabled: boolean, options: RequestOptions = {}): Promise<Dtos["GitCoAuthorSetting"]> {
    return this.#transport.request(gitCoAuthorSet, { enabled }, options);
  }

  promptSuggestionSetting(options: RequestOptions = {}): Promise<Dtos["PromptSuggestionSetting"]> {
    return this.#transport.request(methods["settings.prompt_suggestion"], {}, options);
  }

  setPromptSuggestionSetting(enabled: boolean, options: RequestOptions = {}): Promise<Dtos["PromptSuggestionSetting"]> {
    return this.#transport.request(promptSuggestionSet, { enabled }, options);
  }

  session(sessionId: string): SessionClient { return new SessionClient(this.#transport, sessionId); }
  flow(address: FlowSource): FlowClient { return new FlowClient(this.#transport, address); }

  createSession(request: Dtos["CreateSessionRequest"], options: RequestOptions = {}): Promise<SessionResult<Dtos["SessionView"]>> {
    const { session_id, ...content } = request;
    return this.session(session_id).create(content, options);
  }

  openSession(sessionId: string, options: RequestOptions = {}): Promise<SessionResult<Dtos["SessionView"]>> {
    return this.session(sessionId).open(options);
  }

  async controlHistory(request: Dtos["FlowControlHistoryRequest"], options: RequestOptions = {}): Promise<Dtos["FlowControlHistoryPage"]> {
    if (request.before != null) canonicalUuid(request.before);
    const page = await this.#transport.request(methods["flow.control_history"], request, options);
    const journal = page.batches[0]?.submitted.journal_id;
    const seen = new Set<string>();
    let previous = Infinity;
    for (const batch of page.batches) {
      canonicalUuid(batch.id);
      const receipt = journalCursor(batch.submitted, journal ?? batch.submitted.journal_id);
      source(receipt.sequence < previous && batch.id !== request.before && !seen.has(batch.id), "Control history is out of order");
      seen.add(batch.id);
      previous = receipt.sequence;
    }
    source(page.batches.length <= request.limit && page.batches.length <= page.total &&
      (page.next == null || (page.batches.length === request.limit && page.next === page.batches.at(-1)?.id)), "Invalid control history page");
    return page;
  }

  async submitControlBatch(request: Dtos["ControlFlowBatchRequest"], options: RequestOptions = {}): Promise<Dtos["FlowControlBatchRecord"]> {
    canonicalUuid(request.request_id);
    const targets = new Set<string>();
    const ids = new Set<string>();
    source(request.commands.length > 0, "Select at least one Flow");
    for (const command of request.commands) {
      const flow = flowSource(command.flow);
      const id = canonicalUuid(command.request_id);
      const target = `${flow.session_id}/${flow.instance_id}`;
      source(!targets.has(target) && !ids.has(id), "Control batch contains a duplicate target or request");
      source((command.action === "release_pause") === (command.pause_key != null),
        "Release pause requires an exact pause identity");
      if (command.pause_key != null) canonicalUuid(command.pause_key);
      targets.add(target);
      ids.add(id);
    }
    const batch = await this.#transport.request(methods["flow.control_batch"], request, options);
    const sender = batch.sender.identity;
    source(sameId(request.request_id, batch.id) && batch.sender.kind === "user" && typeof sender === "string" &&
      batch.items.length === request.commands.length, "Control receipt differs from the reviewed batch");
    journalCursor(batch.submitted, batch.submitted.journal_id);
    batch.items.forEach(({ request: recorded }, index) => {
      const original = request.commands[index]!;
      sameFlow(original.flow, recorded.target);
      source(sameId(original.request_id, recorded.id) && original.action === recorded.action &&
        original.expected_revision === recorded.expected_revision && recorded.sender.kind === "user" &&
        typeof recorded.sender.identity === "string" && sameId(sender, recorded.sender.identity) &&
        (original.pause_key == null || sameId(original.pause_key, recorded.pause_key)),
      "Control receipt differs from the reviewed command");
    });
    return batch;
  }

  async controlBatch(id: string, options: RequestOptions = {}): Promise<Dtos["FlowControlBatchRecord"]> {
    canonicalUuid(id);
    const batch = await this.#transport.request(methods["flow.control_status"], { request_id: id }, options);
    source(batch.id === id, "Control details belong to another batch");
    journalCursor(batch.submitted, batch.submitted.journal_id);
    return batch;
  }

  async management(options: RequestOptions = {}): Promise<Dtos["ManagementProfileView"]> {
    const view = await this.#transport.request(methods["management.get"], {}, options);
    managementProfile(view);
    return view;
  }

  async openManagement(options: RequestOptions = {}): Promise<Dtos["OpenManagementResponse"]> {
    const view = await this.#transport.request(methods["management.open"], {}, options);
    managementProfile(view);
    const id = view.profile.management?.session.id;
    source(id != null, "Management was opened without a binding");
    sessionView(id, view.session);
    return view;
  }

  async selectManagement(request: Dtos["SelectManagementRequest"], options: RequestOptions = {}): Promise<Dtos["SelectManagementResponse"]> {
    canonicalUuid(request.request_id);
    canonicalUuid(request.session_id);
    const profile = canonicalUuid(request.expected.journal_id);
    journalCursor(request.expected, profile);
    const reply = await this.#transport.request(methods["management.select"], request, options);
    const receipt = journalCursor(reply.receipt, profile);
    managementProfile(reply.current);
    const current = reply.current.profile;
    source(current.profile_id === profile && current.cursor.sequence >= receipt.sequence &&
      receipt.sequence > request.expected.sequence, "Management receipt is outside the observed Profile");
    if (current.cursor.sequence === receipt.sequence) {
      source(current.cursor.digest === receipt.digest && current.management?.session.id === request.session_id,
        "Management committed a different binding");
    }
    return reply;
  }

  async continuationOrigin(session: string, reviewRemoval: boolean, options: RequestOptions = {}) {
    const result = await this.#transport.request(methods["history.continuation_origin"], {session, review_removal:reviewRemoval}, options);
    source(result.session === session && (reviewRemoval
      ? result.original != null && result.removal?.session === result.original && !!result.removal.removal_digest
      : result.removal == null), "Continuation source belongs to another Session");
    return result;
  }

  async reviewOriginalHistory(session: string, deletion: boolean, options: RequestOptions = {}) {
    const review = await this.#transport.request(methods["history.original_review"], {session, deletion}, options);
    source(review.session === session && (review.removal_digest != null) === deletion, "Original history review belongs to another action");
    return review;
  }

  async editOriginalHistory(review: Dtos["OriginalHistoryReview"], change: Dtos["OriginalHistoryChange"], options: RequestOptions = {}) {
    const matches = change.kind === "rename" ? !review.removal_digest && (change.expected_title ?? null) === (review.title ?? null)
      : change.old_executor_stopped && change.digest === review.removal_digest;
    source(matches, "Select and review the original history before editing it");
    const receipt = await this.#transport.request(methods["history.original_edit"], {session:review.session, change}, options);
    source(receipt.session === review.session && (receipt.kind === "renamed" ? change.kind === "rename" && (receipt.title ?? null) === (change.title ?? null)
      : change.kind === "delete" && receipt.digest === change.digest), "Original history edit belongs to another review");
    return receipt;
  }

  async indexedHistory(request: Dtos["IndexedHistoryQuery"], options: RequestOptions = {}) {
    const page = await this.#transport.request(methods["history.index_list"], request, options);
    source(page.query === request.query && page.offset === request.offset && (!request.revision || page.revision === request.revision) &&
      page.entries.length === Math.min(32, Math.max(0,page.total-page.offset)), "Unexpected indexed directory page");
    return page;
  }

  async reviewIndex(selected: Dtos["IndexedHistorySource"], options: RequestOptions = {}) {
    const review = await this.#transport.request(methods["history.index_review"], selected, options);
    source(review.source.session === selected.session && review.source.index === selected.index, "Index review belongs to another source");
    return review;
  }

  async recoverIndex(review: Dtos["IndexedHistoryReview"], options: RequestOptions = {}) {
    const receipt = await this.#transport.request(methods["history.index_recover"], {source:review.source,digest:review.digest}, options);
    source(receipt.source.index === review.source.index && receipt.source.session === review.source.session && receipt.digest === review.digest, "Index recovery belongs to another review");
    return receipt;
  }

  async reviewHistoricalSession(request: Dtos["HistoricalSessionQuery"], options: RequestOptions = {}) {
    const review = await this.#transport.request(methods["history.session_review"],request,options);
    source(sameHistoricalSession(request.source,review.source) && (!request.owner || samePartition(request.owner,review.owner)) &&
      (!request.digest || request.digest === review.digest) && review.offset === request.offset && review.partition_offset === request.partition_offset &&
      review.preview.length === Math.min(12,Math.max(0,review.context_messages-review.offset)), "Historical Session review changed");
    return review;
  }

  async historicalMessage(request: Dtos["HistoricalMessageQuery"], options: RequestOptions & { recordedText?: boolean } = {}) {
    ordinal(request.message);
    ordinal(request.position.part);
    ordinal(request.position.offset);
    const {recordedText, ...transport} = options;
    const method = recordedText ? methods["history.recorded_message"] : methods["history.session_message"];
    const result = await this.#transport.request(method, request, transport);
    const actual = result.request;
    source(sameHistoricalSession(request.source,actual.source) && samePartition(request.owner,actual.owner) &&
      request.digest === actual.digest && request.message === actual.message && request.position.part === actual.position.part &&
      request.position.offset === actual.position.offset, "Historical message belongs to another review");
    checkMessageTextPage(request.position, result);
    return result;
  }

  async continueHistoricalSession(review: Dtos["HistoricalSessionReview"], options: RequestOptions = {}) {
    if (!review.destination) throw new Error("This partition has no executable continuation");
    const receipt = await this.#transport.request(methods["history.session_continue"], {source:review.source,owner:review.owner,digest:review.digest,source_session:review.source_session,destination:review.destination},options);
    source(sameHistoricalSession(receipt.source,review.source) && samePartition(receipt.owner,review.owner) && receipt.digest === review.digest &&
      receipt.flow.session_id === review.destination && receipt.flow.instance_id === review.destination, "Continuation belongs to another review");
    return receipt;
  }

  listProjects(request: Dtos["ListProjectsRequest"] = {}, options: RequestOptions = {}): Promise<Dtos["ProjectListPage"]> {
    const { after, limit } = request;
    return this.#transport.request(projects, { limit: pageLimit(limit ?? 50, 50),
      ...(after == null ? {} : { after: { ...after } }) }, options);
  }

  readProjectDirectory(request: Dtos["ReadProjectDirectoryRequest"], options: RequestOptions = {}): Promise<Dtos["ReadProjectDirectoryResponse"]> {
    const { after, ...query } = request;
    return this.#transport.request(projectDirectory, { ...query, target: { ...query.target },
      limit: pageLimit(query.limit ?? 50, 50), ...(after == null ? {} : { after: { ...after } }) }, options);
  }

  setProjectPinned(request: Dtos["SetProjectPinnedRequest"], options: RequestOptions = {}): Promise<Dtos["SetProjectPinnedResponse"]> {
    return this.#transport.request(projectPin, request, options);
  }

  editProject(request: Dtos["EditProjectRequest"], options: RequestOptions = {}): Promise<Dtos["EditProjectResponse"]> {
    return this.#transport.request(projectEdit, request, options);
  }

  /** List all preview topics saved for a project directory. Operator tokens only. */
  async listProjectPreviews(projectRoot: string, options: RequestOptions = {}): Promise<Dtos["ProjectPreviewsResponse"]> {
    source(projectRoot.length > 0 && projectRoot.length <= 4096, "Invalid project root");
    return this.#transport.request(methods["project.preview_topics"], { project_root: projectRoot }, options);
  }

  /** Read all blocks of one preview topic. Operator tokens only. */
  async readProjectPreviewTopic(
    projectId: string,
    topicId: string,
    options: RequestOptions = {},
  ): Promise<Dtos["ProjectPreviewTopicResponse"]> {
    const valid = /^[A-Za-z0-9_-]{1,128}$/;
    source(valid.test(projectId) && valid.test(topicId), "Invalid preview topic reference");
    const response = await this.#transport.request(
      methods["project.preview_topic"],
      { project_id: projectId, topic_id: topicId },
      options,
    );
    source(response.project_id === projectId && response.id === topicId, "Preview topic belongs to another artifact");
    return response;
  }

  listWorkspaceRoots(options: RequestOptions = {}): Promise<Dtos["WorkspaceRootsResponse"]> {
    return this.#transport.request(workspaceRoots, {}, options);
  }

  listWorkspaceFolders(request: Dtos["ListWorkspaceFoldersRequest"], options: RequestOptions = {}): Promise<Dtos["WorkspaceFolderResponse"]> {
    return this.#transport.request(workspaceFolders, request, options);
  }

  openWorkspace(request: Dtos["OpenWorkspaceRequest"], options: RequestOptions = {}): Promise<Dtos["WorkspaceOpenResponse"]> {
    return this.#transport.request(workspaceOpen, request, options);
  }

  workspaceOpenStatus(operationId: string, options: RequestOptions = {}): Promise<Dtos["WorkspaceOpenResponse"]> {
    return this.#transport.request(workspaceOpenStatus, { operation_id: operationId }, options);
  }

  listSessions(request: Dtos["ListSessionsRequest"] = {}, options: RequestOptions = {}): Promise<Dtos["ListSessionsResponse"]> {
    return this.#transport.request(methods.list_sessions, request, options);
  }

  /** Read host-wide operator settings catalogs (`providers`, `models`, `aliases`, `mcp`, `media`). */
  async hostSettings(request: Dtos["ReadHostSettingsRequest"], options: RequestOptions = {}): Promise<Dtos["HostSettingsPage"]> {
    const result = await this.#transport.request(methods["host.settings"], request, options);
    source(result.section === request.section, "Host settings section belongs to another request");
    if (result.section === "media") {
      source(result.catalog.sections.length === 3 &&
        (["image", "audio", "video"] as const).every((kind, i) => result.catalog.sections[i]?.kind === kind),
      "Media settings belong to another page");
    } else {
      source(result.catalog.query === request.query && result.catalog.offset === request.offset &&
        result.catalog.rows.length === Math.min(48, Math.max(0, result.catalog.total - request.offset)),
      "Host settings catalog belongs to another page");
      if (result.section === "models" || result.section === "aliases") {
        source(result.catalog.section === request.section &&
          result.catalog.rows.every((row) => (row.options != null) === (request.section === "models")),
        "Model definitions belong to another page");
      }
    }
    return result;
  }

  /** Edit a host-level provider registration (`host.provider.edit`). */
  async editHostProvider(request: Dtos["EditHostProviderRequest"], options: RequestOptions = {}): Promise<Dtos["HostProviderReceipt"]> {
    const result = await this.#transport.request(methods["host.provider.edit"], request, options);
    source(result.scope === request.scope && result.observed_revision === request.revision && result.name === request.name,
      "Provider receipt belongs to another edit");
    return result;
  }

  /** Manage a host-level signed-in provider account (`host.provider.account`). */
  async manageHostProviderAccount(request: Dtos["HostProviderAccountRequest"], options: RequestOptions = {}): Promise<Dtos["HostProviderAccountReceipt"]> {
    const result = await this.#transport.request(methods["host.provider.account"], request, { timeoutMs: 75_000, ...options });
    const reply = result.request;
    source(reply.scope === request.scope && reply.id === request.id && reply.revision === request.revision &&
      reply.action === request.action && (result.refreshed_models != null) === (request.action === "refresh"),
    "Account receipt belongs to another operation");
    return result;
  }

  /** Drive a host-level provider relay sign-in (`host.provider.login`). */
  async hostProviderLogin(request: Dtos["HostProviderLoginRequest"], options: RequestOptions = {}): Promise<Dtos["HostProviderLoginReceipt"]> {
    const result = await this.#transport.request(methods["host.provider.login"], request, options);
    source(result.scope === request.scope && result.request_id === request.request_id, "Sign-in belongs to another request");
    return result;
  }

  /** Edit a host-level model or alias definition (`host.model_definitions.edit`). */
  async editHostModelDefinitions(request: Dtos["EditHostModelDefinitionsRequest"], options: RequestOptions = {}): Promise<Dtos["HostModelDefinitionReceipt"]> {
    const result = await this.#transport.request(methods["host.model_definitions.edit"], request, options);
    source(result.scope === request.scope && result.observed_revision === request.revision && result.name === request.change.name,
      "Model definition receipt belongs to another edit");
    return result;
  }

  /** Edit a host-level MCP server registration (`host.mcp.edit`). */
  async editHostMcp(request: Dtos["EditHostMcpRequest"], options: RequestOptions = {}): Promise<Dtos["HostMcpReceipt"]> {
    const result = await this.#transport.request(methods["host.mcp.edit"], request, options);
    source(result.scope === request.scope && result.original === request.original && (result.name ?? null) ===
      (request.change.kind === "remove" ? null : request.change.kind === "save" ? request.change.name : request.original),
    "MCP settings receipt belongs to another change");
    return result;
  }

  /** Edit host-level media settings (`host.media.edit`). */
  async editHostMedia(request: Dtos["EditHostMediaRequest"], options: RequestOptions = {}): Promise<Dtos["HostMediaReceipt"]> {
    const result = await this.#transport.request(methods["host.media.edit"], request, options);
    source(result.scope === request.scope && result.kind === request.change.kind, "Media settings receipt belongs to another change");
    return result;
  }
}

import { flushSync, mount, unmount } from "svelte";
import { ClientError, RemoteError, cursorId } from "../src/index.ts";
import type { Dtos, DurableCursor, FlowClient } from "../src/index.ts";
import ConversationPane from "./ConversationPane.svelte";
import { atTranscriptEnd, createScrollInteraction, maxScrollTop, paneRowPx, rowsBelow, tailScroll, visibleAnchor, visibleInPane, type ConversationReading, type ReadingPosition, type WorkOverrides } from "./conversation-reading.ts";
import type { ApprovalView } from "./approval-activity.ts";
import type { LinkDown } from "./link-state.ts";
import type { PendingApproval } from "../src/approvals.ts";
import { deviceImageSizeMessage, fitsImageSubmission, imageSizeMessage } from "./composer-images.ts";
import type { ConsoleSettings } from "./composer-settings.ts";
import { createDraftObserver } from "./draft-observer.ts";
import type { DraftObservationState } from "./draft-observer.ts";
import { observeDurable, waitForReadRetry } from "./durable-observer.ts";
import type { DurableObservationState } from "./durable-observer.ts";
import { observeInbox } from "./inbox.ts";
import type { InboxAction, InboxControls, InboxView } from "./inbox.ts";
import { leaseKey, project, hostEntry } from "./live-projection.ts";
import type { Lease, State as ProjectionState } from "./live-projection.ts";
import { sameHistoryHead } from "./history-controller.ts";
import type { HistoryBinding, HistoryController } from "./history-controller.ts";
import { PreferenceEditor, type PreferenceEditorView, type PreferenceReceipts } from "./preference-editor.ts";
import { createPromptSuggestionController, evaluatePromptSuggestionKey, syncPromptSuggestionFromHost } from "./prompt-suggestion-display.ts";
import { maxRecoverySlots, sameRecovery } from "./tab-drafts.ts";
import type { Draft, DraftAttachments, DraftContent, PendingDraft, RecoveryIdentity, RecoverySlot } from "./tab-drafts.ts";
import { recordArtifacts, type ArtifactTargets, type ReadArtifact } from "./tool-output.ts";
import { recordImages, type ImageTargets, type ReadImage } from "./conversation-image.ts";
import { recordWorkDiffs, type DiffTargets, type ReadDiff } from "./work-diff.ts";
import { activityLogs, LOG_PAGE_BYTES, recordWorkLogs, type LogObservation, type LogTarget, type LogTargets, type ReadLog } from "./work-log.ts";
import type { WorkflowObservation } from "./workflow.ts";
import type { ReadUsage, UsageObservation } from "./work-usage.ts";

type Page = Dtos["ConversationPage"];
type Item = Dtos["ConversationItem"];
type InheritedLogDirectory = {
  key: string;
  targets: LogTarget[];
  next: Dtos["ConversationInheritedLogCursor"] | null | undefined;
  clipped: boolean;
  error: string;
  request?: AbortController;
};
export type ConsoleSnapshot = Readonly<{
  targetLabel?: string;
  text: string;
  feedback: string;
  canSend: boolean;
  canCheck: boolean;
  canRetry: boolean;
  editable: boolean;
  hasPending: boolean;
  hasEarlierView: boolean;
  /** Rows below the view, for `↓ N new`; absent or 0 shows `↓ new`. */
  rowsBelow?: number;
  deviceInput?: true;
  deviceImageInput?: true;
  canShowHistory?: boolean;
  canCompletePaths?: boolean;
  canCompleteCommands?: boolean;
  canPrefillInterjections?: boolean;
  canNudge?: boolean;
  canCourseCorrect?: boolean;
  canRedirect?: boolean;
  canAskQuestion?: boolean;
  inbox?: InboxView;
  attachments?: DraftAttachments;
  attachmentsMemoryOnly?: boolean;
  settings?: ConsoleSettings;
  preference?: PreferenceEditorView;
  ghostPrompt?: string;
}>;

export type ConversationConsole = Readonly<{
  pane: HTMLElement;
  draftIdentity: object;
  releaseReadingAnchor: (upward?: boolean) => void;
  toggleLatestWork: () => void;
  toggleLatestTool: () => void;
  inputHistory: () => string[];
  completePaths?: (prefix: string, signal: AbortSignal) => Promise<Dtos["ImagePathCompletions"] | undefined>;
  completeCommands?: (prefix: string, signal: AbortSignal) => Promise<readonly Dtos["InstalledCommand"][]>;
  edit: (text: string) => void;
  inbox: (action: InboxAction) => void;
  send: () => void;
  checkDelivery: () => void;
  retry: () => void;
  jumpLatest: () => void;
  browseModels: (query: string, signal: AbortSignal) => Promise<ConsoleSettings | undefined>;
  editPreference: (expected: string, edit: Dtos["ComposerPreferenceEdit"]) => string | undefined;
  checkPreference: () => void;
  retryPreference: () => void;
  discardPreference: () => void;
  showHistory?: (trigger: HTMLButtonElement) => void;
  askQuestion?: (trigger: HTMLButtonElement) => void;
  dismissGhostPrompt?: () => void;
  addImages: (images: readonly Dtos["InlineImage"][]) => string | undefined;
  removeAttachment: (attachment: Dtos["InlineImage"] | "quote") => void;
  editQuote: (original: string | undefined, text: string) => string | undefined;
}>;

type Status = (text: string, loading?: boolean, failed?: boolean) => void;

export type ConversationMemory = {
  page: Page;
  before: Dtos["ConversationBefore"] | null | undefined;
  items: readonly Item[];
  scrollTop: number;
  followingTail: boolean;
  work: WorkOverrides;
  artifactTargets: ArtifactTargets;
  imageTargets: ImageTargets;
  messageTargets?: WeakMap<Item, Dtos["ConversationMessageLocator"]>;
  diffTargets: DiffTargets;
  diffIndexClipped: boolean;
  logTargets: LogTargets;
  logIndexClipped: boolean;
};

export type ConversationDraftView = Readonly<{
  check: () => Promise<Page | undefined>;
  head: () => Page["head"] | undefined;
  appendQuote: (expected: Page["head"], text: string) => string | undefined;
  latestUsage: () => UsageObservation | undefined;
  logs: () => LogObservation | undefined;
}>;

export type ConversationSeed = Pick<ConversationMemory, "page" | "followingTail">;

type ConversationOptions = {
  projectRoot?: string | null | undefined;
  targetLabel?: string;
  cached?: ConversationMemory;
  seed?: ConversationSeed;
  reading?: { archive: ConversationReading; scope: string };
  verified?: (draft: ConversationDraftView) => void;
  executionChanged?: () => void;
  /** True while the live observation cannot reach the daemon (reconnecting); the header then reads Offline. */
  linkDown?: (down: LinkDown) => void;
  pauseWhenHidden?: boolean;
  live?: boolean;
  imagePaths?: boolean;
  filePaths?: boolean;
  commandCompletions?: boolean;
  nudges?: boolean;
  courseCorrections?: boolean;
  redirects?: boolean;
  artifacts?: boolean;
  images?: boolean;
  messagePages?: boolean;
  recordedText?: boolean;
  workDiffs?: boolean;
  workLogs?: boolean;
  workUsage?: boolean;
  workWorkflow?: boolean;
  /** The daemon sends the audited input fields of each tool call (operator tokens only). */
  toolInput?: boolean;
  /** The daemon has `flow.media`. Without it a media tile would only show a failed read. */
  media?: boolean;
  /** The daemon has `flow.preview_block`. Enables inline rendering of `preview.push` artifacts. */
  previewBlock?: boolean;
  /** The daemon has `flow.preview_interact`. Enables declarative interactive controls on `preview.push` blocks. */
  previewInteract?: boolean;
  /** The daemon has `flow.prompt_suggestion`. Enables focused next-turn ghost prompt suggestions. */
  promptSuggestions?: boolean;
  /** Execution, Goal, and open interaction state gating prompt suggestion eligibility. */
  suggestionState?: {
    changes: EventTarget;
    execution: () => Dtos["FlowExecutionResponse"] | undefined;
    requireExecution?: boolean;
    goal?: () => Dtos["OverviewGoal"] | null | undefined;
    hasOpenInteraction?: () => boolean;
  };
  operator?: Pick<import("./OperatorPanels.svelte").OperatorPanelsTarget, "history" | "goals" | "memory" | "knowledgeEdit" | "knowledgeOrganize" | "mcp" | "mcpBrowser" | "mcpConfig" | "mediaSettings" | "providers" | "providerLogin" | "providerAccount" | "providerTest" | "definitions" | "modelTest" | "storage" | "workspace" | "worktrees" | "changeWorktree" | "inboxHistory" | "links" | "previews" | "management" | "directory" | "watchers" | "cancelWatcher" | "saveWatcher" | "timers" | "cancelTimer" | "flowAt" | "navigateTo" | "suggest" | "goalReceipts" | "refreshed">;
  history?: HistoryController;
  fork?: (request: Dtos["ForkSourceReviewRequest"], trigger: HTMLButtonElement, current: () => boolean,
    after?: Dtos["ForkSourceReviewRequest"]) => void;
  openForkSource?: (origin: Dtos["ForkRecordSource"]) => void;
  askQuestion?: (page: Page, trigger: HTMLButtonElement) => void;
  approvals?: {
    changes: EventTarget;
    current: () => ApprovalView | undefined;
    review: (view: ApprovalView, request: PendingApproval, trigger: HTMLButtonElement, source: "tool" | "workflow") => void;
  };
  inbox?: InboxControls;
  active: () => boolean;
  settingsFocus?: EventTarget;
  preferenceReceipt?: { archive: PreferenceReceipts; scope: string };
  retain?: (memory: ConversationMemory) => void;
  draftFor?: (page: Page) => Draft;
  deviceInput?: true;
  deviceImageInput?: true;
  console?: (snapshot: ConsoleSnapshot, actions: ConversationConsole) => void;
};

function cacheable(items: readonly Item[]): boolean {
  if (items.length > 250) return false;
  let textUnits = 0;
  for (const item of items) {
    if (item.body.kind !== "message") continue;
    for (const part of item.body.parts) {
      if (part.kind === "text" || part.kind === "quote" || part.kind === "thinking") {
        textUnits += part.text.length;
      }
    }
    if (textUnits > 256 * 1024) return false;
  }
  return true;
}

function recordKey({
  commit,
  fact,
  item,
  message,
}: Dtos["ConversationItemId"]): string {
  return [commit, fact, item, message].join(":");
}

function pageIdentity(page: Page): string {
  return [page.source.cursor.journal_id, page.head.branch, page.head.version].join(":");
}

function workWitness(item: Item): boolean {
  return item.work != null &&
    (item.work.role === "work" || item.work.role === "final_answer") &&
    item.body.kind === "message" &&
    item.body.role !== "system" &&
    item.body.parts.length > 0 &&
    !hostEntry(item);
}

export function showConversation(
  flow: FlowClient,
  content: HTMLElement,
  status: Status,
  closed: AbortSignal,
  options: ConversationOptions,
): void {
  if (closed.aborted) return;
  const cached = options.cached;
  let page = cached?.page;
  let before = cached?.before;
  let items: readonly Item[] = cached?.items ?? [];
  const artifactTargets: ArtifactTargets = cached?.artifactTargets ?? new WeakMap();
  const messageTargets = cached?.messageTargets ?? new WeakMap<Item, Dtos["ConversationMessageLocator"]>();
  const imageTargets: ImageTargets = cached?.imageTargets ?? new WeakMap();
  const diffTargets: DiffTargets = cached?.diffTargets ?? new Map();
  const logTargets: LogTargets = cached?.logTargets ?? new Map();
  let inheritedLogs: InheritedLogDirectory | undefined;
  let workWitnesses = new Map<string, Item>();
  let diffIndexClipped = cached?.diffIndexClipped ?? false;
  let logIndexClipped = cached?.logIndexClipped ?? false;
  let placeholder = "Loading conversation";
  let verified = false;
  let draft: Draft = { text: "", edit: 0, changes: new EventTarget() };
  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  let loading = false;
  let dirty = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let reading: Promise<Page | undefined> | undefined;
  let observation: AbortController | undefined;
  let observationAfter: Readonly<DurableCursor> | undefined;
  let observationState: DurableObservationState | undefined;
  let readError = "";
  let earlierReadFailed = false;
  let settings: Dtos["FlowComposerResponse"] | undefined;
  let settingsEdition = 0;
  const preferences = options.preferenceReceipt && new PreferenceEditor(
    flow, closed, () => settings, syncComposer, refreshSettings, options.preferenceReceipt,
  );
  const devicePreferences = options.deviceInput && preferences !== undefined;
  let composerSettled = !options.console || (Boolean(options.deviceInput) && !devicePreferences);

  function visibleSettings(value: Dtos["FlowComposerResponse"]): ConsoleSettings {
    if (!devicePreferences) return value;
    return {
      model: value.model, origins: value.origins ?? null, catalog: value.catalog ?? null,
      edit_revisions: value.edit_revisions ? { model: value.edit_revisions.model, reasoning: value.edit_revisions.reasoning } : null,
    };
  }

  async function refreshSettings(): Promise<void> {
    const edition = ++settingsEdition;
    try {
      const { result } = await (preferences ? flow.prepareComposer({ signal: closed }) : flow.composer({}, { signal: closed }));
      if (!closed.aborted && edition === settingsEdition) {
        if (typeof result.prompt_suggestion === "boolean") {
          syncPromptSuggestionFromHost(result.prompt_suggestion);
        }
        const motionChanged = settings?.metrics_animation !== result.metrics_animation;
        settings = result;
        composerSettled = true;
        syncComposer();
        if (motionChanged && page) syncTranscript();
      }
    } catch {
      // Keep the last confirmed settings during a temporary read failure, but unblock suggestions once settled.
      if (!closed.aborted && edition === settingsEdition && !composerSettled) {
        composerSettled = true;
        syncComposer();
      }
    }
  }

  function refreshFocusedSettings(): void {
    if (!options.active()) return;
    if (!preferences?.view().busy) void refreshSettings();
    preferences?.check();
  }
  let contentBelow = false;
  let rowsAbove = 0;
  let followingTail = options.seed?.followingTail ?? cached?.followingTail ?? true;
  let projection: ProjectionState | undefined;
  let shown: Dtos["FlowDraftSnapshot"] | null = null;
  let pending: Dtos["FlowDraftSnapshot"] | undefined;
  const checkpoints = new Map<string, DurableCursor>();
  let frame = 0;
  let scrollFrame = 0;
  let cachedRowPx = paneRowPx(content);
  let deferredOlderPage: Page | undefined;
  let deferredOlderTimer: ReturnType<typeof setTimeout> | undefined;
  let readingAnchor: { node: HTMLElement; top: number; manual: boolean } | undefined;
  const tail = tailScroll(content, closed, () => {
    interaction.syncClampedTop();
    updateReadingPosition();
  });
  const releaseAnchor = (upward?: boolean) => {
    if (upward) interaction.noteUpwardIntent();
    else { tail.cancel(); readingAnchor = undefined; }
  };
  const releaseAndDetachUp = () => {
    tail.cancel();
    readingAnchor = undefined;
    if (followingTail) {
      followingTail = false;
      syncComposer();
    }
    scheduleScrollSync();
  };
  const interaction = createScrollInteraction(content, closed, {
    onCancelTail: () => {
      tail.cancel();
      if (readingAnchor?.manual) readingAnchor = undefined;
    },
    onUserScrollUp: releaseAndDetachUp,
    onInteractionEnd: () => {
      flushDeferredOlderPage();
      scheduleScrollSync();
    },
  });
  const live = options.live ? createDraftObserver({ flow, signal: closed, onState: newDraftState }) : undefined;
  if (options.pauseWhenHidden && document.visibilityState === "hidden") live?.pause();

  const inbox = options.inbox && observeInbox(flow, closed, () => verified && options.active(),
    options.inbox, syncComposer);

  const history: HistoryBinding = {
    flow, signal: closed, active: options.active, page: () => verified ? page : undefined,
    refresh: schedule,
    untouched: () => draft.edit === 0 && !draft.text && !draft.attachments && !draft.recovery && canExchangeDraft(),
    savedRecoveries: () => (draft.recovery?.slots ?? []).map(({ operation, input }) => ({ operation, input })),
    swapSaved: (identity) => {
      if (!canExchangeDraft()) return false;
      const slots = [...(draft.recovery?.slots ?? [])];
      const index = slots.findIndex((slot) => sameRecovery(slot, identity));
      if (index === -1) return false;
      installExchange(draft, identity, slots, index);
      return true;
    },
    recoveryAction: (operation, input) => {
      if (!canExchangeDraft()) return "blocked";
      const identity = { operation, input };
      const state = draft.recovery;
      if (sameRecovery(state?.selected, identity)) return "return";
      if (state?.slots.some((slot) => sameRecovery(slot, identity))) return "swap";
      if (state?.slots.length === maxRecoverySlots) return "blocked";
      return draft.text || draft.attachments ? "swap" : "recover";
    },
    recover: async (record, input, allowed) => {
      const owner = draft;
      const edit = owner.edit;
      const operation = record.request.request_id;
      const identity = { operation, input };
      const current = () => allowed() && !closed.aborted && owner === draft && owner.edit === edit &&
        record.status.state === "applied" && sameHistoryHead(page?.head, record.status.head) &&
        history.recoveryAction(operation, input) !== "blocked";
      if (!current()) return;
      const slots = [...(owner.recovery?.slots ?? [])];
      let index = slots.findIndex((slot) => sameRecovery(slot, identity));
      let candidates: readonly string[] | undefined;
      if (index === -1) {
        const { result } = await flow.historyRecoverInput(record, input, { signal: closed });
        if (!current()) return;
        candidates = result.recoverable_inputs;
        const { text, quote, images } = result;
        const attachments = {
          ...(quote == null ? {} : { quote }),
          ...(images.length === 0 ? {} : { images }),
        };
        index = slots.push({ ...identity, alternate: {
          text, ...(quote != null || images.length ? { attachments } : {}),
        } }) - 1;
      }
      installExchange(owner, identity, slots, index);
      return { candidates };
    },
  };

  function canExchangeDraft(): boolean {
    return !draft.pending && !draft.busy && !inbox?.snapshot()?.busy;
  }

  function installExchange(owner: Draft, identity: RecoveryIdentity, slots: RecoverySlot[], index: number): void {
    const previous = slots.findIndex((slot) => sameRecovery(slot, owner.recovery?.selected));
    if (previous !== -1 && previous !== index) exchangeDraft(owner, slots, previous);
    exchangeDraft(owner, slots, index);
    owner.recovery = { slots, ...(previous === index ? {} : { selected: identity }) };
    owner.edit++;
    const saved = owner.persist?.() === "saved";
    owner.attachmentsMemoryOnly = owner.attachments !== undefined && !saved;
    if (!saved) owner.feedback = "Draft exchange is available in this tab until refresh.";
    else delete owner.feedback;
    owner.changes.dispatchEvent(new Event("change"));
  }

  function exchangeDraft(owner: Draft, slots: RecoverySlot[], index: number): void {
    const slot = slots[index]!;
    const alternate: DraftContent = { text: owner.text,
      ...(owner.attachments === undefined ? {} : { attachments: owner.attachments }) };
    owner.text = slot.alternate.text;
    if (slot.alternate.attachments === undefined) delete owner.attachments;
    else owner.attachments = slot.alternate.attachments;
    slots[index] = { ...slot, alternate };
  }

  content.replaceChildren();
  const transcript = mount(ConversationPane, {
    target: content,
    props: {
      loadEarlier: () => { void read(true); },
      reviewApproval: (view, request, trigger, source) => {
        if (verified && options.active() && page) options.approvals?.review(view, request, trigger, source);
      },
      refresh: () => { void read(); },
      anchor: (node: HTMLElement) => {
        tail.cancel();
        followingTail = false;
        readingAnchor = visibleInPane(node, content) ? { node, top: node.getBoundingClientRect().top, manual: true } : undefined;
        syncComposer();
      },
    },
  });
  if (cached) transcript.restoreWorkOverrides(cached.work);

  function saveReading(): void {
    if (!verified || !page || !options.reading || content.clientHeight === 0) return;
    const node = followingTail ? undefined : visibleAnchor(content);
    const key = node?.dataset.readingKey;
    const anchor = node && key
      ? { key, offset: node.getBoundingClientRect().top - content.getBoundingClientRect().top }
      : undefined;
    options.reading.archive.save(options.reading.scope, page, {
      ...(anchor ? { anchor } : {}), work: transcript.workOverrides(),
    });
  }
  function refreshArtifactFocus(): void {
    const active = options.active() && (!options.pauseWhenHidden || document.visibilityState !== "hidden");
    if (!active) tail.cancel();
    transcript.updateArtifactFocus(active);
    if (!active && inheritedLogs?.request) {
      inheritedLogs.request.abort();
      delete inheritedLogs.request;
      syncTranscript();
    }
  }
  function checkDetailTarget(
    locator: Pick<Dtos["ConversationImageLocator"], "source" | "head">,
    signal: AbortSignal,
  ): void {
    if (signal.aborted || !verified || !options.active() ||
        !sameHistoryHead(page?.head, locator.head) ||
        page?.source.cursor.journal_id !== locator.source.cursor.journal_id)
      throw new DOMException("Conversation view changed", "AbortError");
  }
  const readMessage = async (locator: Dtos["ConversationMessageLocator"], position: Dtos["ConversationTextPosition"], signal: AbortSignal,
    seek?: Dtos["ConversationTextSeek"]) => {
    const request = AbortSignal.any([closed, signal]);
    checkDetailTarget(locator, request);
    const {result} = options.recordedText
      ? await flow.recordedMessage({locator, position, tool_only: false, ...(seek === undefined ? {} : {seek})}, {signal: request})
      : await flow.conversationMessage({locator, position}, {signal: request});
    checkDetailTarget(locator, request);
    return result;
  };
  const readImage: ReadImage = async ({ locator }, signal) => {
    const request = AbortSignal.any([closed, signal]);
    checkDetailTarget(locator, request);
    const { result } = await flow.conversationImage({ locator }, { signal: request });
    checkDetailTarget(locator, request);
    return result;
  };
  const readDiff: ReadDiff = async ({ locator }, offset, limit, signal) => {
    const request = AbortSignal.any([closed, signal]);
    checkDetailTarget(locator, request);
    const { result } = await flow.conversationDiff({ locator, offset, limit }, { signal: request });
    checkDetailTarget(locator, request);
    return result;
  };
  const logObservations = new WeakMap<AbortSignal, string>();
  const readLog: ReadLog = async ({ locator, bytes }, offset, signal, progress) => {
    const request = AbortSignal.any([closed, signal]);
    const range = { locator, offset, limit: LOG_PAGE_BYTES };
    checkDetailTarget(locator, request);
    let id = logObservations.get(signal);
    if (!id) {
      const observation = crypto.randomUUID();
      logObservations.set(signal, observation);
      id = observation;
      request.addEventListener("abort", () => {
        void flow.conversationLog({
          ...range, verification: { id: observation, cancel: true },
        }, { signal: AbortSignal.timeout(2000) }).catch(() => {});
      }, { once: true });
    }
    let observed = 0;
    let expectedBytes = bytes;
    for (;;) {
      checkDetailTarget(locator, request);
      const { result } = await flow.conversationLog({ ...range, verification: { id } }, { signal: request });
      checkDetailTarget(locator, request);
      if ((result.state === "ready" || result.state === "verifying") &&
        expectedBytes !== undefined && result.total_bytes !== expectedBytes)
        throw new ClientError("protocol", "Bash log extent changed during verification");
      if (result.state !== "verifying") return result;
      if (result.verified_bytes <= observed)
        throw new ClientError("protocol", "Log verification did not advance");
      expectedBytes = result.total_bytes;
      observed = result.verified_bytes;
      progress(result);
    }
  };
  const readUsage: ReadUsage = async (locator, signal) => {
    const request = AbortSignal.any([closed, signal]);
    checkDetailTarget(locator, request);
    const { result } = await flow.conversationUsage({ locator }, { signal: request });
    checkDetailTarget(locator, request);
    return result;
  };

  function workObservation(item: Item | undefined) {
    if (!verified || !page || !item?.work) return;
    const { lease } = item.work;
    return {
      key: JSON.stringify([pageIdentity(page), leaseKey(lease)]),
      locator: { source: page.source, head: page.head, item: item.id, lease },
    };
  }

  function usageObservation(item: Item | undefined): UsageObservation | undefined {
    const target = options.workUsage && item && workWitness(item) && workObservation(item);
    if (target) return { ...target, read: readUsage };
  }

  const readWorkflow: WorkflowObservation["read"] = async (params, signal) => {
    const request = AbortSignal.any([closed, signal]);
    checkDetailTarget(params.locator, request);
    const { result } = await flow.conversationWorkflow(params, { signal: request });
    checkDetailTarget(params.locator, request);
    return result;
  };

  function workRows(entries: readonly Item[]): Map<string, Item> {
    const witnesses = new Map<string, Item>();
    for (const item of entries) {
      if (!item.work) continue;
      const key = leaseKey(item.work.lease);
      // An oversized message still has its address. Prefer a known visible message whenever possible.
      if (workWitness(item) || (options.workWorkflow && item.body.kind === "deferred" && !witnesses.has(key)))
        witnesses.set(key, item);
    }
    return witnesses;
  }
  const artifactObservations = new WeakMap<AbortSignal, string>();
  const readArtifact: ReadArtifact = async (target, offset, signal, progress) => {
    const request = AbortSignal.any([closed, signal]);
    const locator = target.locator;
    if (!("id" in locator)) {
      checkDetailTarget(locator, request);
      const {part, ...message} = locator;
      const {result} = await flow.recordedMessage({locator: message, position: {part, offset}, tool_only: true}, {signal: request});
      checkDetailTarget(locator, request);
      if (result.state !== "ready") return result;
      const end = offset + new TextEncoder().encode(result.text).length;
      if (end > target.bytes || (result.next == null ? end !== target.bytes : end >= target.bytes))
        throw new ClientError("protocol", "Recorded tool output size changed");
      return {state: "ready", offset, next_offset: end, content: result.text, total_bytes: target.bytes, has_more: result.next != null};
    }
    const range = { locator, offset, limit: 8192 };
    let id = artifactObservations.get(signal);
    let observed = 0;
    for (;;) {
      checkDetailTarget(target.locator, request);
      const { result } = await flow.conversationArtifact({
        ...range, ...(id ? { verification: { id } } : {}),
      }, { signal: request });
      checkDetailTarget(target.locator, request);
      if (!id && result.state === "verification_budget" && result.progressive) {
        const observation = crypto.randomUUID();
        artifactObservations.set(signal, observation);
        id = observation;
        request.addEventListener("abort", () => {
          void flow.conversationArtifact({
            ...range, verification: { id: observation, cancel: true },
          }, { signal: AbortSignal.timeout(2000) }).catch(() => {});
        }, { once: true });
        continue;
      }
      if (result.state !== "verifying") return result;
      if (result.total_bytes !== target.bytes || result.verified_bytes <= observed)
        throw new ClientError("protocol", "Output verification did not advance");
      observed = result.verified_bytes;
      progress(result);
    }
  };
  const uploadSizeMessage = options.deviceInput ? deviceImageSizeMessage : imageSizeMessage;

  function syncActions(): ConversationConsole {
    const owner = draft;
    const isCurrent = () => !closed.aborted && verified && owner === draft;
    return {
      pane: content, draftIdentity: owner,
      completePaths: async (prefix, signal) => {
        if (!options.imagePaths || !isCurrent() || !options.active()) return;
        const request = {signal: AbortSignal.any([signal, closed])};
        const result = options.filePaths ? await flow.pathCompletions(prefix, request) : await flow.imagePaths(prefix, request);
        return isCurrent() && options.active() ? result : undefined;
      },
      completeCommands: async (prefix, signal) => {
        if (!options.commandCompletions || !isCurrent() || !options.active()) return [];
        const rows = await flow.commandCompletions(prefix, {signal: AbortSignal.any([signal, closed])});
        return isCurrent() && options.active() ? rows : [];
      },
      releaseReadingAnchor: releaseAnchor,
      toggleLatestWork: () => transcript.toggleLatestWork(),
      toggleLatestTool: () => transcript.toggleLatestTool(), inputHistory: () => transcript.inputHistory(),
      inbox: (action) => { if (isCurrent()) inbox?.act(action); },
      browseModels: async (query, signal) => {
        if (!isCurrent() || !options.active() || signal.aborted) return;
        if (devicePreferences && !settings?.origins) await refreshSettings();
        if (!isCurrent() || !options.active() || signal.aborted || !settings?.origins) return;
        const { result } = await flow.composer({ catalog_query: query }, { signal: AbortSignal.any([signal, closed]) });
        if (isCurrent() && options.active() && !signal.aborted) {
          if (typeof result.prompt_suggestion === "boolean") {
            syncPromptSuggestionFromHost(result.prompt_suggestion);
          }
          return visibleSettings(result);
        }
      },
      editPreference: (revision, edit) => {
        if (devicePreferences && edit.field !== "model" && edit.field !== "reasoning") return;
        if (isCurrent() && options.active()) return preferences?.edit(revision, edit);
      },
      checkPreference: () => { if (isCurrent() && options.active()) preferences?.check(); },
      retryPreference: () => { if (isCurrent() && options.active()) preferences?.retry(); },
      discardPreference: () => { if (isCurrent() && options.active()) preferences?.discard(); },
      showHistory: (trigger) => {
        if (isCurrent()) options.history?.branches(history, trigger);
      },
      askQuestion: (trigger) => {
        if (isCurrent() && options.active() && page) options.askQuestion?.(page, trigger);
      },
      dismissGhostPrompt: () => {
        if (isCurrent()) promptSuggestions.dismiss(promptSuggestionKey());
      },
      addImages: (images) => {
        if ((options.deviceInput && !options.deviceImageInput) || !isCurrent() || !options.active() ||
            owner.pending || owner.busy || !images.length) return;
        const attachments = { ...owner.attachments, images: [...(owner.attachments?.images ?? []), ...images] };
        if (!fitsImageSubmission(owner.text, attachments, options.deviceInput)) return uploadSizeMessage;
        owner.attachments = attachments;
        owner.edit++;
        saveDraft();
        syncComposer();
      },
      removeAttachment: (attachment) => {
        if (!isCurrent() || !options.active() || owner.pending || owner.busy || !owner.attachments) return;
        const { quote, images } = owner.attachments;
        if (attachment === "quote" ? quote === undefined : !images?.includes(attachment)) return;
        const nextQuote = attachment === "quote" ? undefined : quote;
        const nextImages = images?.filter((image) => image !== attachment);
        if (nextQuote === undefined && !nextImages?.length) delete owner.attachments;
        else owner.attachments = { ...(nextQuote === undefined ? {} : { quote: nextQuote }),
          ...(nextImages?.length ? { images: nextImages } : {}) };
        owner.edit++;
        saveDraft();
        syncComposer();
      },
      editQuote: (original, text) => {
        if (!isCurrent() || !options.active() || owner.attachments?.quote !== original)
          return "The quote changed. Reopen it to edit.";
        return setQuote(text);
      },
      edit: (text) => {
        if (!isCurrent()) return;
        owner.text = text;
        owner.edit++;
        if (saveTimer !== undefined) clearTimeout(saveTimer);
        saveTimer = setTimeout(saveDraft, 150);
        syncComposer();
      },
      send: () => { if (isCurrent()) void submit(); },
      checkDelivery: () => { if (isCurrent()) void checkDelivery(); },
      retry: () => { if (isCurrent()) void submit(true); },
      jumpLatest: () => {
        if (!isCurrent()) return;
        readingAnchor = undefined;
        tail.start();
      },
    };
  }

  let consoleOwner: Draft | undefined;
  let consoleActions: ConversationConsole;
  const promptSuggestions = createPromptSuggestionController(() => syncComposer());

  function promptSuggestionKey(): string | undefined {
    const state = options.suggestionState;
    return evaluatePromptSuggestionKey({
      enabled: Boolean(options.promptSuggestions),
      hasConsole: Boolean(options.console),
      aborted: closed.aborted,
      verified,
      active: options.active(),
      composerSettled,
      address: flow.address,
      page,
      items,
      draftBusy: Boolean(draft.busy),
      draftPending: draft.pending !== undefined,
      draftText: draft.text,
      hasAttachments: draft.attachments !== undefined,
      hasLiveDraft: shown?.active != null,
      inboxTotal: inbox?.snapshot()?.page?.total ?? 0,
      hasApprovalAttention: Boolean(options.approvals?.current()?.attention),
      execution: state?.execution(),
      ...(state?.requireExecution !== undefined ? { requireExecution: state.requireExecution } : {}),
      goal: state?.goal?.(),
      hasOpenInteraction: Boolean(state?.hasOpenInteraction?.()),
    });
  }

  function syncComposer(): void {
    if (closed.aborted || !options.console) return;
    if (consoleOwner !== draft) {
      consoleOwner = draft;
      consoleActions = syncActions();
    }
    const queue = inbox?.snapshot();
    const suggestionKey = promptSuggestionKey();
    const head = page?.head;
    promptSuggestions.sync(suggestionKey, async (signal) => {
      if (!head) return null;
      const { result } = await flow.promptSuggestion(head, { signal: AbortSignal.any([closed, signal]) });
      return result.suggestion ?? null;
    });
    const ghostPrompt = promptSuggestions.visible(suggestionKey);
    options.console({
      targetLabel: options.targetLabel || flow.address.instance_id.slice(0, 8),
      text: draft.text,
      feedback: draft.feedback ?? "",
      editable: verified,
      canSend: verified && !draft.busy && draft.pending === undefined && (draft.text.trim() !== "" || draft.attachments !== undefined),
      canCheck: verified && draft.pending !== undefined && !draft.busy,
      canRetry: verified && !draft.busy && draft.retryReady === true && draft.pending?.text !== undefined,
      hasPending: draft.pending !== undefined,
      hasEarlierView: page !== undefined && !followingTail && contentBelow,
      rowsBelow: contentBelow ? rowsAbove : 0,
      ...(options.deviceInput ? { deviceInput: true } : {}),
      ...(options.deviceImageInput ? { deviceImageInput: true } : {}),
      canShowHistory: verified && options.history !== undefined,
      canCompletePaths: verified && !!options.imagePaths,
      canPrefillInterjections: verified && !options.deviceInput,
      canNudge: verified && !!options.nudges && !options.deviceInput,
      canCourseCorrect: verified && !!options.courseCorrections && !options.deviceInput,
      canRedirect: verified && !!options.redirects && !options.deviceInput,
      canCompleteCommands: verified && !!options.commandCompletions,
      canAskQuestion: verified && options.askQuestion !== undefined,
      ...(queue === undefined ? {} : { inbox: queue }),
      ...(draft.attachments === undefined ? {} : { attachments: draft.attachments }),
      ...(draft.attachments && draft.attachmentsMemoryOnly ? { attachmentsMemoryOnly: true } : {}),
      ...(settings ? { settings: visibleSettings(settings) }
        : devicePreferences && verified ? { settings: { model: { status: "pending" } } } : {}),
      ...(preferences ? { preference: preferences.view() } : {}),
      ...(ghostPrompt ? { ghostPrompt } : {}),
    }, consoleActions);
  }

  function saveDraft(): void {
    if (saveTimer !== undefined) clearTimeout(saveTimer);
    saveTimer = undefined;
    const saved = draft.persist?.();
    const memoryOnly = draft.attachments !== undefined && saved !== "saved";
    if (Boolean(draft.attachmentsMemoryOnly) !== memoryOnly) {
      draft.attachmentsMemoryOnly = memoryOnly;
      syncComposer();
    }
  }

  function setQuote(text: string): string | undefined {
    if (draft.busy || draft.pending) return "Resolve the current delivery before editing the quote.";
    const images = draft.attachments?.images;
    const attachments = { ...(images?.length ? { images } : {}), ...(text.trim() ? { quote: text } : {}) };
    if (attachments.quote !== undefined && !fitsImageSubmission(draft.text, attachments, options.deviceInput)) return uploadSizeMessage;
    if (attachments.quote !== undefined || images?.length) draft.attachments = attachments;
    else delete draft.attachments;
    draft.edit++;
    saveDraft();
    draft.changes.dispatchEvent(new Event("change"));
  }

  function useDraft(next: Draft): void {
    if (draft === next) return;
    saveDraft();
    draft.changes.removeEventListener("change", syncComposer);
    draft.changes.removeEventListener("accepted", schedule);
    draft = next;
    draft.changes.addEventListener("change", syncComposer, { signal: closed });
    draft.changes.addEventListener("accepted", schedule, { signal: closed });
    if (draft.pending && !draft.busy) void checkDelivery();
  }

  const syncApprovals = () => transcript.updateApprovals(verified && options.active() ? options.approvals?.current() : undefined);
  options.approvals?.changes.addEventListener("change", syncApprovals, { signal: closed });

  let lastDraftActive = false;

  function syncTranscript(): void {
    syncApprovals();
    if (pending && page && pending.head.branch === page.head.branch && pending.head.version === page.head.version &&
        pending.after.sequence <= page.source.cursor.sequence &&
        (cursorId(page.source.cursor) === cursorId(pending.after) || checkpoints.has(cursorId(pending.after)))) {
      shown = pending;
      pending = undefined;
    }
    const draftActive = shown?.active != null;
    if (draftActive !== lastDraftActive) {
      lastDraftActive = draftActive;
      syncComposer();
    }
    const previous = projection;
    const next = page === undefined ? undefined : project({
      flow: page.flow, head: page.head, cursor: page.source.cursor, items,
      snapshot: shown, verifiedCheckpoints: [...checkpoints.values(), ...(shown ? [shown.after] : [])],
      ...(verified && (options.workDiffs || options.workLogs || options.workWorkflow) ? {
        workDetails: { has: key => diffTargets.has(key) || logTargets.has(key) || (!!options.workWorkflow && workWitnesses.has(key)) },
      } : {}),
    }, previous);
    projection = next?.state;
    transcript.update({
      rows: next?.rows ?? [],
      ...(verified && page && options.operator && (options.operator.history || options.operator.goals || options.operator.memory || options.operator.mcp || options.operator.definitions || options.operator.storage || options.operator.suggest || options.operator.previews)
        ? { operator: { ...options.operator, flow, head:page.head, catalogChanged: () => { options.operator?.refreshed(); void refreshSettings(); }, current: () => verified && !closed.aborted && options.active() } } : {}),
      placeholder,
      hasEarlier: before != null,
      loading,
      ...(!loading && readError && (!page || earlierReadFailed) ? { readProblem: readError } : {}),
      ...((options.artifacts || options.recordedText) && verified ? { artifacts: { targets: artifactTargets, read: readArtifact } } : {}),
      ...(options.messagePages && verified ? {messages: {targets:messageTargets, read:readMessage}} : {}),
      // Generated files are read by name from this Flow's own media folder. Only operator tokens may.
      ...(options.operator && options.media && verified ? { media: (name, offset, length, signal) =>
        flow.media(name, offset, length, { signal: AbortSignal.any([closed, signal]) }) } : {}),
      ...(options.previewBlock && verified ? {
        previewScope: `${flow.address.session_id}/${flow.address.instance_id}`,
        previewBlock: (projectId, topicId, blockId, signal) =>
          flow.previewBlock(projectId, topicId, blockId, { signal: AbortSignal.any([closed, signal]) }),
      } : {}),
      ...(options.previewBlock && options.previewInteract && verified ? { previewInteract: (request, signal) =>
        flow.previewInteract(request, { signal: signal ? AbortSignal.any([closed, signal]) : closed }) } : {}),
      ...(options.images && verified ? { images: part => {
        const target = imageTargets.get(part);
        return target && { key: target.key, read: signal => readImage(target, signal) };
      } } : {}),
      ...(options.workDiffs && verified ? { diffs: { targets: diffTargets, read: readDiff, clipped: diffIndexClipped } } : {}),
      ...(options.workLogs && verified ? { logs: { targets: logTargets, read: readLog, clipped: logIndexClipped } } : {}),
      ...(verified && inheritedLogs ? { inheritedLogs: {
        targets: inheritedLogs.targets, read: readLog, clipped: inheritedLogs.clipped,
        loading: inheritedLogs.request !== undefined, error: inheritedLogs.error,
        ...(inheritedLogs.next ? { more: (trigger: HTMLButtonElement) => void loadInheritedLogs(trigger) } : {}),
      } } : {}),
      ...(options.workWorkflow && verified ? { workflow: (lease: Lease) => {
        const target = workObservation(workWitnesses.get(leaseKey(lease)));
        return target && { ...target, animateMetrics: settings?.metrics_animation === true, read: readWorkflow };
      } } : {}),
      ...(options.workUsage && verified ? { usage: (lease: Lease) => usageObservation(workWitnesses.get(leaseKey(lease))) } : {}),
      ...(verified && options.history && !options.console ? { branches: (trigger: HTMLButtonElement) => {
        if (options.active()) options.history?.branches(history, trigger);
      } } : {}),
      ...(verified && page && (options.history || options.fork) ? { history: {
        canRevert: (item) => options.history !== undefined && page !== undefined && flow.canRevert(item, page.head),
        canForkBefore: (item) => options.fork !== undefined && page !== undefined && flow.canRevert(item, page.head),
        review: (item, trigger) => {
          if (!page || !options.active()) return;
          const fork = options.fork;
          const intent = fork && flow.forkReviewAt(item, page.head, "before");
          const after = fork && flow.forkReviewAt(item, page.head, "after");
          const forkBefore = fork && intent ? () => fork(intent, trigger, () =>
            verified && options.active() && sameHistoryHead(page?.head, intent.expected_head), after) : undefined;
          if (options.history) options.history.revert(history, item, trigger, forkBefore);
          else forkBefore?.();
        },
      } } : {}),
      ...(verified && page && options.fork ? { fork: (trigger: HTMLButtonElement) => {
        if (!page || !options.active()) return;
        const head = page.head;
        options.fork?.({ observed: page.source, expected_head: head }, trigger, () =>
          verified && options.active() && sameHistoryHead(page?.head, head));
      } } : {}),
      ...(verified && options.openForkSource ? { openForkSource: (origin: Dtos["ForkRecordSource"]) => {
        if (options.active()) options.openForkSource?.(origin);
      } } : {}),
    });
  }

  function rememberCheckpoint(receipt: DurableCursor): void {
    checkpoints.set(cursorId(receipt), receipt);
    if (checkpoints.size > 96) {
      const oldest = checkpoints.keys().next().value;
      if (oldest !== undefined) checkpoints.delete(oldest);
    }
  }

  function queueDraftDraw(): void {
    if (frame || closed.aborted) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (!closed.aborted && page) draw(followingTail, true);
    });
  }

  let durableDown = false;
  let durableStopped = false;
  let draftDown = false;
  /** Retrying observations are "reconnecting"; a stopped one will not retry, so the header hint must not say it does. */
  const linkDown = (): LinkDown => (durableDown || draftDown ? "reconnecting" : durableStopped ? "stopped" : false);
  function newDraftState(state: DraftObservationState): void {
    // "detached" means the daemon answered but holds no draft for this head: that is not an outage.
    draftDown = state.state === "reconnecting";
    options.linkDown?.(linkDown());
    if (state.state === "ready") {
      if (state.reset) shown = null;
      pending = state.snapshot;
      queueDraftDraw();
      if (page && pending.after.sequence > page.source.cursor.sequence) schedule();
    } else if (state.state === "head_reset" || state.state === "detached" || state.state === "stopped") {
      shown = null;
      pending = undefined;
      queueDraftDraw();
    } else if (state.state === "stale_head") schedule();
  }

  function clearDeferredOlderPage(): void {
    deferredOlderPage = undefined;
    if (deferredOlderTimer !== undefined) {
      clearTimeout(deferredOlderTimer);
      deferredOlderTimer = undefined;
    }
  }

  function installOlderPage(next: Page): void {
    clearDeferredOlderPage();
    recordDetails(next);
    before = next.before;
    items = [...next.items, ...items];
    if (options.workUsage || options.workWorkflow) workWitnesses = workRows(items);
    draw(false, true);
  }

  function flushDeferredOlderPage(force = false): void {
    if (!deferredOlderPage || closed.aborted) return;
    if (!force && interaction.elasticOrTouching) return;
    const next = deferredOlderPage;
    installOlderPage(next);
  }

  function updateReadingPosition(): void {
    const below = content.clientHeight > 0 && !atTranscriptEnd(content);
    const next = !readingAnchor?.manual && !below && !interaction.interacting;
    const rows = below ? rowsBelow(content, cachedRowPx) : 0;
    if (next) readingAnchor = undefined;
    if (next !== followingTail || below !== contentBelow || rows !== rowsAbove) {
      contentBelow = below;
      rowsAbove = rows;
      followingTail = next;
      syncComposer();
    }
  }

  let pendingScrollMovedUp = false;
  function scheduleScrollSync(): void {
    if (scrollFrame || closed.aborted) return;
    scrollFrame = requestAnimationFrame(() => {
      scrollFrame = 0;
      if (closed.aborted) return;
      const movedUp = pendingScrollMovedUp;
      pendingScrollMovedUp = false;
      updateReadingPosition();
      if (!followingTail && !tail.running && !readingAnchor?.manual) {
        const node = visibleAnchor(content);
        readingAnchor = node ? { node, top: node.getBoundingClientRect().top, manual: false } : undefined;
      }
      flushDeferredOlderPage();
      const clamped = Math.max(0, Math.min(content.scrollTop, maxScrollTop(content)));
      const nearingStart = movedUp && clamped < Math.min(320, content.clientHeight * 0.45);
      if (nearingStart && !tail.running && !followingTail && !readingAnchor?.manual && !deferredOlderPage &&
          !interaction.elasticOrTouching && before && verified && !loading && !earlierReadFailed &&
          content.clientHeight > 0 && options.active()) {
        void read(true);
      }
    });
  }

  function draw(scrollToTail: boolean, preserveAnchor: boolean, restored?: ReadingPosition["anchor"]): void {
    if (!preserveAnchor || restored) tail.cancel();
    if (tail.running) { flushSync(syncTranscript); return; }
    const manual = preserveAnchor && readingAnchor?.manual && readingAnchor.node.isConnected;
    const keepTail = scrollToTail && !manual && !interaction.interacting;
    const anchor = !keepTail && preserveAnchor ? visibleAnchor(content) : undefined;
    if (keepTail || !preserveAnchor) readingAnchor = undefined;
    else if (anchor && !readingAnchor?.node.isConnected)
      readingAnchor = { node: anchor, top: anchor.getBoundingClientRect().top, manual: false };
    flushSync(syncTranscript);
    const restoredNode = restored && Array.from(content.querySelectorAll<HTMLElement>("[data-reading-key]"))
      .find(node => node.dataset.readingKey === restored.key);
    if (restoredNode && restored) {
      const rect = restoredNode.getBoundingClientRect();
      const offset = Math.max(1 - rect.height, Math.min(restored.offset, content.clientHeight - 1));
      content.scrollTop += rect.top - content.getBoundingClientRect().top - offset;
      readingAnchor = { node: restoredNode, top: restoredNode.getBoundingClientRect().top, manual: false };
    } else if (keepTail) {
      const target = maxScrollTop(content);
      if (Math.abs(content.scrollTop - target) > 0.5) content.scrollTop = target;
    } else if (readingAnchor?.node.isConnected) {
      const delta = readingAnchor.node.getBoundingClientRect().top - readingAnchor.top;
      if (Math.abs(delta) > 0.5) content.scrollTop += delta;
    } else if (!preserveAnchor) {
      content.scrollTop = 0;
    }
    interaction.syncClampedTop();
    updateReadingPosition();
  }

  function schedule(): void {
    dirty = true;
    if (loading || timer !== undefined || closed.aborted) return;
    timer = setTimeout(() => {
      timer = undefined;
      void read();
    }, 200);
  }

  function syncStatus(): void {
    if (closed.aborted) return;
    if (readError) {
      if (page && !earlierReadFailed) status(readError, false, true);
      else status("");
    } else if (observationState?.state === "checking_source") {
      status("Checking conversation source", true);
    } else if (observationState?.state === "reconnecting") {
      status("Reconnecting", true);
    } else if (observationState?.state === "stopped") {
      const reason = observationState.reason;
      const failures = {
        authentication: "Connection expired. Reconnect to continue.",
        authorization: "Live updates are unavailable for this Flow.",
        contract: "This host cannot provide live updates.",
        source: "Conversation source changed. Refresh to check again.",
        unavailable: "Live updates are unavailable. Refresh to retry.",
      };
      status(failures[reason], false, true);
    } else {
      status("");
    }
  }

  async function observe(after: Readonly<DurableCursor>, read: AbortController): Promise<void> {
    try {
      await observeDurable({
        source: flow.address,
        after,
        signal: AbortSignal.any([closed, read.signal]),
        open: (cursor, signal) => flow.observeEvents({ after: cursor }, { signal }),
        refresh: async (signal) => {
          const fresh = await checkLatest(signal);
          if (!signal.aborted && fresh) observationAfter = fresh.source.cursor;
          return fresh;
        },
        onBatch: (receipt) => {
          observationAfter = receipt;
          if (live) rememberCheckpoint(receipt);
          inbox?.invalidate(receipt);
          if (inbox) syncComposer();
          // Conversation and execution retain their own typed read boundaries.
          options.executionChanged?.();
          schedule();
        },
        onState: (state) => {
          const wasDown = durableDown || durableStopped;
          observationState = state;
          durableDown = state.state === "reconnecting" || state.state === "checking_source";
          durableStopped = state.state === "stopped";
          options.linkDown?.(linkDown());
          syncStatus();
          if (state.state === "connected" && wasDown) {
            options.executionChanged?.();
            schedule();
          }
        },
      });
    } finally {
      if (observation === read) observation = undefined;
    }
  }

  function observeVisible(): void {
    if (options.pauseWhenHidden) refreshArtifactFocus();
    if (options.pauseWhenHidden && document.visibilityState === "hidden") {
      // A backgrounded WebView can be suspended before the edit timer fires.
      if (saveTimer !== undefined) saveDraft();
      saveReading();
      live?.pause();
      observation?.abort();
      observation = undefined;
      return;
    }
    live?.resume();
    if (observation || !observationAfter || closed.aborted) return;
    const read = new AbortController();
    observation = read;
    void observe(observationAfter, read);
  }

  function read(older = false, propagate = false): Promise<Page | undefined> {
    if (reading) return reading;
    reading = readPage(older, propagate).finally(() => { reading = undefined; });
    return reading;
  }

  async function checkLatest(signal = closed): Promise<Page | undefined> {
    await reading?.catch(() => undefined);
    if (signal.aborted || closed.aborted) return;
    return read(false, true);
  }

  function inheritedTargets(next: Page): LogTarget[] {
    const { source, head, inherited_logs } = next;
    return (inherited_logs?.entries ?? []).map(({ record, receipt, handle, bytes }) => ({
      key: JSON.stringify([head.branch, head.version, receipt.digest, record.item, handle]),
      locator: { source, head, record, receipt },
      bytes, drained: undefined, epoch: 0,
    }));
  }

  async function loadInheritedLogs(trigger: HTMLButtonElement): Promise<void> {
    const directory = inheritedLogs;
    const installed = page;
    if (!verified || !options.active() || !installed || !directory?.next || directory.request) return;
    const previous = trigger.previousElementSibling;
    if (previous instanceof HTMLElement) {
      followingTail = false;
      readingAnchor = { node: previous, top: previous.getBoundingClientRect().top, manual: true };
    }
    const request = new AbortController();
    directory.request = request;
    directory.error = "";
    const signal = AbortSignal.any([closed, request.signal]);
    const current = () => !signal.aborted && directory === inheritedLogs &&
      directory.request === request && options.active();
    syncTranscript();
    try {
      const { result } = await flow.conversation({
        include_work_logs: true,
        inherited_logs_after: directory.next,
        limit: 1,
      }, { signal });
      if (!current()) return;
      if (result.state !== "ready" || !result.page.inherited_logs)
        throw new Error("Could not load more inherited logs.");
      if (!sameHistoryHead(result.page.head, installed.head))
        throw new Error("Conversation changed. Refresh before loading more logs.");
      const logs = result.page.inherited_logs;
      const container = trigger.parentElement;
      const focused = trigger === document.activeElement;
      directory.targets = [...directory.targets, ...inheritedTargets(result.page)];
      directory.next = logs.next;
      directory.clipped = logs.truncated;
      draw(followingTail, true);
      if (focused && container instanceof HTMLDetailsElement && container.open && previous instanceof HTMLElement) {
        previous.nextElementSibling?.querySelector<HTMLElement>("summary")?.focus({ preventScroll: true });
      }
    } catch (error) {
      if (current()) directory.error = error instanceof Error ? error.message : "Could not load more inherited logs.";
    } finally {
      if (directory.request === request) {
        delete directory.request;
        if (!closed.aborted && directory === inheritedLogs) syncTranscript();
      }
    }
  }

  function recordDetails(next: Page): void {
    if (options.messagePages) for (const item of next.items) {
      if (item.body.kind === "deferred") messageTargets.set(item, {source:next.source, head:next.head, item:item.id});
    }
    if (options.artifacts || options.recordedText) recordArtifacts(artifactTargets, next, !!options.recordedText, !!options.artifacts);
    if (options.images) recordImages(imageTargets, next);
    if (options.workDiffs) {
      recordWorkDiffs(diffTargets, next, options.projectRoot);
      diffIndexClipped ||= next.work_diffs?.truncated === true;
    }
    if (options.workLogs) {
      recordWorkLogs(logTargets, next);
      logIndexClipped ||= next.work_logs?.truncated === true;
      const logs = next.inherited_logs;
      const first = logs?.entries[0];
      const key = first && [pageIdentity(next), cursorId(first.receipt), logs?.publication_digest].join(":");
      if (key !== inheritedLogs?.key) {
        inheritedLogs?.request?.abort();
        inheritedLogs = key && logs ? {
          key, targets: inheritedTargets(next), next: logs.next, clipped: logs.truncated, error: "",
        } : undefined;
      }
    }
  }

  function installPage(next: Page, restored?: ReadingPosition, earlier: readonly Page[] = []): void {
    const sameSource = page !== undefined && pageIdentity(page) === pageIdentity(next);
    if (!sameSource) {
      saveReading();
      transcript.restoreWorkOverrides(restored?.work ?? new Map());
      diffTargets.clear();
      diffIndexClipped = false;
      logTargets.clear();
      logIndexClipped = false;
    }
    for (const previous of earlier) recordDetails(previous);
    recordDetails(next);
    const incoming = earlier.length ? [...earlier.flatMap(previous => previous.items), ...next.items] : next.items;
    const lastLoaded = items.at(-1);
    const lastKey = lastLoaded === undefined ? undefined : recordKey(lastLoaded.id);
    const canMerge = sameSource && lastKey !== undefined && incoming.some((item) => recordKey(item.id) === lastKey);
    const first = incoming[0];
    const seam = canMerge && first ? items.findIndex((item) => recordKey(item.id) === recordKey(first.id)) : -1;
    if (seam > 0) items = [...items.slice(0, seam), ...incoming];
    else {
      before = (earlier[0] ?? next).before;
      items = incoming;
    }
    if (options.workUsage || options.workWorkflow) workWitnesses = workRows(items);
    if (!sameSource) checkpoints.clear();
    page = next;
    if (live) {
      rememberCheckpoint(next.source.cursor);
      live.bind(next, true);
    }
    draw(followingTail, sameSource, restored?.anchor);
    if (!verified) {
      verified = true;
      options.verified?.(draftView);
      if (devicePreferences && document.visibilityState !== "hidden") refreshFocusedSettings();
    }
    options.executionChanged?.();
    if (options.draftFor) useDraft(options.draftFor(next));
    inbox?.install(next.head, next.source.cursor);
    options.history?.installed(history);
    if (!observation && (!options.pauseWhenHidden || !observationAfter || observationState?.state === "stopped")) {
      observationAfter = next.source.cursor;
    }
    observeVisible();
  }

  async function readConversation(cursor?: Dtos["ConversationBefore"] | null, signal = closed) {
    const request = {
      ...(cursor == null ? {} : { before: cursor }),
      ...(live || options.artifacts || options.recordedText || options.images || options.workUsage || options.workWorkflow || options.toolInput ? { include_source_parts: true } : {}),
      ...(options.toolInput ? { include_tool_input: true } : {}),
      ...(options.workDiffs ? { include_work_diffs: true } : {}),
      ...(options.workLogs ? { include_work_logs: true } : {}),
    };
    let { result } = await flow.conversation(request, { signal });
    for (const delay of [200, 600, 1200]) {
      if (result.state !== "capacity" || result.kind !== "readers_busy" || !await waitForReadRetry(delay, signal)) break;
      ({ result } = await flow.conversation(request, { signal }));
    }
    return result;
  }

  async function readEarlierUntil(next: Page, contains: (pages: readonly Page[]) => boolean): Promise<Page[]> {
    const pages = [next];
    // Restore within the normal retained-history window using the same verified pagination.
    const signal = AbortSignal.any([closed, AbortSignal.timeout(3000)]);
    for (;;) {
      if (contains(pages)) return pages.slice(0, -1);
      const cursor = pages[0]!.before;
      if (!cursor || signal.aborted || pages.length === 7) return [];
      try {
        const result = await readConversation(cursor, signal);
        if (result.state !== "ready" || result.page.items.length === 0) return [];
        pages.unshift(result.page);
      } catch {
        // The confirmed newest page remains usable when older history cannot be restored.
        return [];
      }
    }
  }

  async function readPage(older: boolean, propagate: boolean): Promise<Page | undefined> {
    if (closed.aborted) return;
    const cursor = older ? before : undefined;
    if (older && cursor == null) return;
    loading = true;
    dirty = false;
    syncTranscript();
    try {
      const result = await readConversation(cursor);
      if (closed.aborted) return;
      if (result.state === "capacity") {
        readError = result.kind === "readers_busy"
          ? "The host is reading other conversations. Try again in a moment."
          : result.kind === "source_record" || result.kind === "decode_work"
            ? "A history record exceeds the host’s per-record limit."
            : "This part of the history exceeds the host’s read limit.";
        earlierReadFailed = older;
        syncStatus();
        return;
      }
      const next = result.page;
      placeholder = "No messages yet";
      if (older) {
        if (interaction.elasticOrTouching) {
          clearDeferredOlderPage();
          deferredOlderPage = next;
          deferredOlderTimer = setTimeout(() => flushDeferredOlderPage(true), 450);
        } else {
          installOlderPage(next);
        }
      } else {
        clearDeferredOlderPage();
        const restored = !page && options.reading ? options.reading.archive.read(options.reading.scope, next) : undefined;
        const key = restored?.anchor?.key;
        const last = items.at(-1);
        const prior = page && last && pageIdentity(page) === pageIdentity(next) ? recordKey(last.id) : undefined;
        const earlier = key
          ? await readEarlierUntil(next, pages => {
            const entries = pages.flatMap(part => part.items);
            const witnesses = workRows(entries);
            return project({ flow: next.flow, head: next.head, cursor: next.source.cursor, items: entries,
              workDetails: { has: id => (!!options.workWorkflow && witnesses.has(id)) || diffTargets.has(id) || logTargets.has(id) },
            }).rows.some(row => row.key === key);
          })
          : prior && next.before
            ? await readEarlierUntil(next, pages => pages.some(part => part.items.some(item => recordKey(item.id) === prior)))
            : undefined;
        if (closed.aborted) return;
        installPage(next, restored, earlier);
      }
      readError = "";
      earlierReadFailed = false;
      syncStatus();
      return next;
    } catch (error) {
      if (!closed.aborted) {
        readError =
          error instanceof Error ? error.message : "Conversation read failed";
        earlierReadFailed = older;
        syncStatus();
      }
      if (propagate) throw error;
    } finally {
      loading = false;
      if (!closed.aborted) {
        syncTranscript();
        syncComposer();
        if (dirty) schedule();
      }
    }
  }

  function accept(owner: Draft, original: PendingDraft): void {
    if (owner.pending !== original) return;
    delete owner.pending;
    delete owner.retryReady;
    if (owner.edit === original.edit) {
      owner.text = "";
      delete owner.attachments;
    }
    delete owner.feedback;
    owner.persist?.();
    owner.changes.dispatchEvent(new Event("accepted"));
  }

  async function checkDelivery(): Promise<void> {
    const owner = draft;
    const original = owner.pending;
    if (!verified || !original || owner.busy) return;
    owner.busy = true;
    owner.retryReady = false;
    owner.feedback = "Checking delivery";
    syncComposer();
    try {
      const known = await flow.inputStatus(original.request_id, {
        signal: closed,
      });
      if (known.result.observation) accept(owner, original);
      else {
        owner.retryReady = original.text !== undefined;
        owner.feedback = owner.retryReady
          ? "Delivery unknown"
          : "Delivery unknown. The original text is unavailable for retry.";
      }
    } catch (error) {
      if (!closed.aborted)
        owner.feedback =
          error instanceof Error ? error.message : "Delivery check failed.";
    } finally {
      delete owner.busy;
      owner.changes.dispatchEvent(new Event("change"));
    }
  }

  async function submit(retry = false): Promise<void> {
    const owner = draft;
    if (closed.aborted || !verified || owner.busy || !page) return;
    if (retry ? !owner.retryReady || owner.pending?.text === undefined : owner.pending || (!owner.text.trim() && !owner.attachments)) return;
    const original = owner.pending ?? {
      request_id: crypto.randomUUID(),
      text: owner.text,
      head: page.head,
      edit: owner.edit,
      ...(owner.attachments === undefined ? {} : { attachments: owner.attachments }),
    };
    const text = original.text;
    if (text === undefined) return;
    const directive = options.deviceInput ? null : /^\s*!(nudge|course-correct|redirect)(?:\s([\s\S]*))?$/iu.exec(text);
    const command = directive?.[1]?.toLowerCase();
    const body = directive?.[2] ?? "";
    if (command === "redirect" && (!options.redirects || !/^\S+$/u.test(body.trim()) || original.attachments?.quote || original.attachments?.images?.length)) {
      owner.feedback = !options.redirects ? "Flow redirect is unavailable on this host." : "Enter one Flow entry name without attachments.";
      syncComposer();
      return;
    }
    if (command === "course-correct" && (!options.courseCorrections || !body.trim() || original.attachments?.images?.length)) {
      owner.feedback = !options.courseCorrections ? "Course correction is unavailable on this host." :
        original.attachments?.images?.length ? "Course correction accepts text and a quote. Remove the images to send it." : "Enter the course correction text.";
      syncComposer();
      return;
    }
    if (command === "nudge" && !body.trim() && !original.attachments?.quote && !original.attachments?.images?.length) {
      owner.feedback = "Enter a message to nudge this Flow.";
      syncComposer();
      return;
    }
    if (options.deviceInput && text.trimStart().startsWith("/")) {
      owner.feedback = "Slash commands require the local workbench.";
      syncComposer();
      return;
    }
    if (options.deviceInput && !options.deviceImageInput && original.attachments?.images?.length) {
      owner.feedback = "This device does not have permission to send images.";
      syncComposer();
      return;
    }
    if ((options.deviceInput || original.attachments?.images?.length) &&
        !fitsImageSubmission(text, original.attachments ?? {}, options.deviceInput)) {
      owner.feedback = uploadSizeMessage;
      syncComposer();
      return;
    }
    owner.pending = original;
    owner.busy = true;
    owner.retryReady = false;
    owner.feedback = "Sending";
    owner.persist?.();
    syncComposer();
    try {
      // The receipt belongs to the captured draft even after the view closes.
      const request = {
        request_id: original.request_id,
        expected_head: original.head,
        user: { text: directive ? body : text, ...original.attachments },
      };
      if (command === "nudge") await flow.nudge(request);
      else if (command === "course-correct") await flow.courseCorrect(request);
      else if (command === "redirect") await flow.redirect(request);
      else await flow.submit(request);
      accept(owner, original);
      // Sending brings the conversation to its tail, as the terminal's submit does (`scroll_to_tail`).
      if (owner === draft && !closed.aborted) { readingAnchor = undefined; tail.start(); }
    } catch (error) {
      const oversized = options.deviceInput && error instanceof ClientError && error.status === 413;
      const rejected = oversized ||
        (error instanceof ClientError && error.outcome === "not_sent") ||
        (error instanceof RemoteError && (error.code === -32002 || (directive !== null && error.code === -32003)));
      if (!retry && rejected && owner.pending === original) {
        delete owner.pending;
        owner.persist?.();
        if (owner === draft) schedule();
      }
      if (oversized) owner.feedback = uploadSizeMessage;
      else if (rejected) owner.feedback = error instanceof Error ? error.message : "Send rejected";
      else owner.feedback = error instanceof RemoteError ? error.message + " · Check delivery" : "Delivery unknown";
    } finally {
      delete owner.busy;
      owner.changes.dispatchEvent(new Event("change"));
    }
  }

  const resize = new ResizeObserver(() => {
    cachedRowPx = paneRowPx(content);
    if (content.clientHeight === 0 || tail.running) return;
    if (readingAnchor?.manual && readingAnchor.node.isConnected) {
      const delta = readingAnchor.node.getBoundingClientRect().top - readingAnchor.top;
      if (Math.abs(delta) > 0.5) content.scrollTop += delta;
      interaction.syncClampedTop();
    } else if (followingTail && !interaction.interacting && page !== undefined) {
      const target = maxScrollTop(content);
      if (Math.abs(content.scrollTop - target) > 0.5) content.scrollTop = target;
      interaction.syncClampedTop();
    } else if (!followingTail && !interaction.interacting && readingAnchor?.node.isConnected) {
      const delta = readingAnchor.node.getBoundingClientRect().top - readingAnchor.top;
      if (Math.abs(delta) > 0.5) content.scrollTop += delta;
      interaction.syncClampedTop();
    }
    updateReadingPosition();
  });
  resize.observe(content);
  const transcriptRoot = content.querySelector(".transcript");
  if (transcriptRoot) resize.observe(transcriptRoot);
  content.addEventListener("scroll", () => {
    const state = interaction.observeScroll();
    if (state.movedUp) {
      pendingScrollMovedUp = true;
      if (followingTail) {
        followingTail = false;
        syncComposer();
      }
    }
    if (readingAnchor && (!readingAnchor.node.isConnected ||
        (!readingAnchor.manual && Math.abs(readingAnchor.node.getBoundingClientRect().top - readingAnchor.top) >= 1))) {
      readingAnchor = undefined;
    }
    scheduleScrollSync();
  }, { signal: closed, passive: true });
  window.addEventListener("pagehide", () => {
    saveDraft();
    saveReading();
  }, { signal: closed });
  closed.addEventListener(
    "abort",
    () => {
      saveDraft();
      saveReading();
      if (verified && page && options.retain) {
        const retained = cacheable(items);
        if (retained || cacheable(page.items)) {
          options.retain({
            page,
            before: retained ? before : page.before,
            items: retained ? items : page.items,
            scrollTop: retained ? content.scrollTop : 0,
            followingTail: !retained || followingTail,
            work: transcript.workOverrides(),
            artifactTargets,
            imageTargets, messageTargets,
            diffTargets,
            diffIndexClipped,
            logTargets,
            logIndexClipped,
          });
        }
      }
      promptSuggestions.dispose();
      clearDeferredOlderPage();
      if (timer !== undefined) clearTimeout(timer);
      cancelAnimationFrame(frame);
      cancelAnimationFrame(scrollFrame);
      resize.disconnect();
      void unmount(transcript);
    },
    { once: true },
  );
  if (options.pauseWhenHidden) {
    document.addEventListener("visibilitychange", observeVisible, { signal: closed });
    window.addEventListener("pageshow", observeVisible, { signal: closed });
    if (devicePreferences) document.addEventListener("visibilitychange", () => {
      if (verified && document.visibilityState !== "hidden") refreshFocusedSettings();
    }, { signal: closed });
  }
  document.addEventListener("visibilitychange", syncComposer, { signal: closed });
  options.approvals?.changes.addEventListener("change", syncComposer, { signal: closed });
  options.suggestionState?.changes.addEventListener("change", syncComposer, { signal: closed });
  options.settingsFocus?.addEventListener("change", refreshFocusedSettings, { signal: closed });
  options.settingsFocus?.addEventListener("change", refreshArtifactFocus, { signal: closed });
  options.settingsFocus?.addEventListener("change", syncComposer, { signal: closed });
  refreshArtifactFocus();
  if (options.console && !options.deviceInput) {
    if (options.active()) refreshFocusedSettings();
    else void refreshSettings();
  }
  const draftView: ConversationDraftView = {
    check: () => {
      if (devicePreferences && verified) refreshFocusedSettings();
      return checkLatest();
    },
    head: () => verified && !closed.aborted ? page?.head : undefined,
    latestUsage: () => usageObservation(page?.items.filter(workWitness).at(-1)),
    logs: () => verified && logTargets.size > 0 ? { targets: activityLogs(logTargets), read: readLog } : undefined,
    appendQuote: (expected, text) => {
      if (closed.aborted || !verified || !sameHistoryHead(page?.head, expected)) return "Source branch changed. Review the target again.";
      const quote = draft.attachments?.quote;
      return setQuote(quote ? `${quote}\n\n${text}` : text);
    },
  };
  const seed = options.seed;
  if (seed) {
    placeholder = "No messages yet";
    installPage(seed.page);
    flushSync(syncTranscript);
  } else if (cached) {
    flushSync(syncTranscript);
    content.scrollTop = cached.followingTail ? maxScrollTop(content) : cached.scrollTop;
    interaction.syncClampedTop();
  }
  syncComposer();
  if (!seed) void read();
}

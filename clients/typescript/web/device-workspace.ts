import { createLinkState } from "./link-state.ts";
import { mediaRailDrawer } from "./shell-layout.ts";
import { mount, unmount } from "svelte";
import SessionFork from "./SessionFork.svelte";
import { BrowserDeviceClient, canonicalUuid, ClientError, methods } from "../src/index.ts";
import type { BrowserDeviceSession, DeviceRegistration, Dtos, Fetch, FlowClient, NativeDeviceSession, PairedDeviceClient, SharedSession } from "../src/index.ts";
import { deviceInvitationOrigin, sameDeviceScope } from "../src/devices.ts";
import { ApprovalActivity, type ApprovalView } from "./approval-activity.ts";
import { ApprovalReceipts } from "./approval-receipts.ts";
import { bindBrowserNotifications } from "./browser-notifications.ts";
import { confirmQuestionBring, includesReceipt } from "./conversation-target.ts";
import { flowWindows } from "./flow-windows.ts";
import { sameHistoryHead } from "./history-controller.ts";
import { QuestionDrafts } from "./question-drafts.ts";
import { QuestionWindow, type QuestionControls, questionImageMethod, questionKeepMethods, questionLiveMethod, questionMethods,
  questionModelMethods, questionPromptSuggestionMethod, questionRefreshMethods, questionStopMethods } from "./question-window.ts";
import { showConversation } from "./conversation.ts";
import type { ConversationDraftView, ConversationMemory, ConversationSeed } from "./conversation.ts";
import { ConversationReading } from "./conversation-reading.ts";
import { ExecutionActivity, type ActivityView } from "./execution-activity.ts";
import { FlowOverview, type OverviewView } from "./flow-overview.ts";
import { historyDialog } from "./history-dialog.ts";
import type { InboxControls } from "./inbox.ts";
import { InteractionActivity, type InteractionView } from "./interaction-activity.ts";
import { PreferenceReceipts } from "./preference-editor.ts";
import { mergeFlowPages } from "./session-catalog.ts";
import { sharedConsole } from "./shared-console.ts";
import type { WorkbenchElements } from "./shell-elements.ts";
import { bindDraft, ConversationDrafts } from "./tab-drafts.ts";

const renewalKey = "atman.device.renewal";
const accessMargin = 30_000;
const firstRecoveryDelay = 1_000;
const maxRecoveryDelay = 30_000;
const pairingChanged = "Pairing changed in another tab. Reconnect to open the new Session.";

function node<K extends keyof HTMLElementTagNameMap>(tag: K, style: string, text = ""): HTMLElementTagNameMap[K] {
  const result = document.createElement(tag);
  result.className = style;
  result.textContent = text;
  return result;
}

function action(label: string, style: string, run: () => void): HTMLButtonElement {
  const button = node("button", style, label);
  button.type = "button";
  button.addEventListener("click", run);
  return button;
}

function rejected(error: unknown): boolean {
  return error instanceof ClientError && error.status === 401;
}

function transientFailure(error: unknown): boolean {
  return error instanceof ClientError && (error.kind === "transport" || error.kind === "timeout" ||
    error.status === 429 || (error.status !== undefined && error.status >= 500));
}

function checkDevice(expected: BrowserDeviceSession | undefined, actual: BrowserDeviceSession): void {
  if (expected && (actual.device.id !== expected.device.id || !sameDeviceScope(actual.device.scope, expected.device.scope))) {
    throw new ClientError("source", pairingChanged);
  }
}

function savedFlow(storage: Storage | undefined, key: string, write?: string): string | undefined {
  try {
    if (write) storage?.setItem(key, write);
    else return canonicalUuid(storage?.getItem(key) ?? "");
  } catch { /* Browser storage is optional. */ }
}

function viewStorage(native: boolean): Storage | undefined {
  try { return native ? window.localStorage : window.sessionStorage; }
  catch { return undefined; }
}

function takeNotificationLink(): string | undefined {
  if (!location.hash.startsWith("#notification=")) return;
  const entries = [...new URLSearchParams(location.hash.slice(1))];
  history.replaceState(history.state, "", location.pathname + location.search);
  if (entries.length !== 1) return;
  try { return canonicalUuid(entries[0]![1]); }
  catch { return undefined; }
}

type Binding = {
  device: DeviceRegistration;
  info: SharedSession;
  client: PairedDeviceClient;
  key: string;
  revalidate: () => Promise<void>;
  lifetime: AbortController;
  questions?: QuestionControls;
  approvals?: true;
  execution?: true;
  overview?: "resources" | "full";
  defaultFlow?: true;
  sessionFork?: true;
  defaultFlowPending?: true;
  modelSettings?: true;
  interactions?: true;
  live?: true;
  workDetails?: { artifacts: boolean; workDiffs: boolean; workLogs: boolean; workUsage: boolean; workWorkflow: boolean };
  history?: true;
  images?: true;
  previewBlocks?: true;
  previewInteract?: true;
  promptSuggestions?: true;
  inbox?: InboxControls;
  ready?: true;
};

export type NativeNoticeTap = Readonly<{
  notification_id: string;
  device_id: string;
  ticket: string;
}>;

type Notice = { id: string; tap?: NativeNoticeTap };
type NativeNotificationControls = {
  check(): Promise<void>;
  beforeSignOut(): Promise<void>;
  destroy(): void;
};

export function bindDeviceWorkbench(elements: WorkbenchElements, native?: {
  session: NativeDeviceSession;
  scanInvitation: () => Promise<string | null>;
  beforePair?: (signal: AbortSignal) => Promise<void>;
  bindNotifications?: (button: HTMLButtonElement, client: PairedDeviceClient) => NativeNotificationControls | undefined;
  notificationTaps?: {
    pending: () => Promise<NativeNoticeTap | undefined>;
    acknowledge: (ticket: string) => Promise<void>;
    watch: (notify: () => void) => Promise<() => Promise<void>>;
  };
}): () => void {
  const { shell, sidebarToggle, sidebar, sessions, search, showSessionTitle, tabs, content, composer, status,
    connectionState, disconnectButton, settingsButton, refreshButton, forkStatusButton, presentFlowMap, showConversationTarget: revealConversation,
    openApprovals, openApprovalQueue, presentApprovals, bindApprovalActions, presentActivity, bindActivityActions,
    presentInteractions, bindInteractionActions, presentUsage, presentLogs, presentOverview, bindOverviewActions } = elements;
  const linkState = createLinkState(connectionState);
  const life = new AbortController();
  const listener = { signal: life.signal };
  const pairedKey = "atman.device.paired";
  const wasPaired = (value?: boolean): boolean => {
    try {
      if (value === true) localStorage.setItem(pairedKey, "1");
      else if (value === false) localStorage.removeItem(pairedKey);
      return localStorage.getItem(pairedKey) === "1";
    } catch { return false; }
  };
  let auth: BrowserDeviceClient | undefined;
  let authInitError: string | undefined;
  if (!native) {
    try {
      auth = new BrowserDeviceClient({ origin: location.origin });
    } catch (error) {
      authInitError = error instanceof Error ? error.message : "Browser pairing requires HTTPS.";
    }
  }
  const narrow = matchMedia(mediaRailDrawer);
  const memory = new Map<string, ConversationMemory>();
  const storage = viewStorage(native !== undefined);
  const drafts = new ConversationDrafts(storage, "paired");
  const preferences = new PreferenceReceipts(storage);
  const reading = new ConversationReading(storage);
  const historyUI = historyDialog(storage, life.signal);
  let input: ReturnType<typeof sharedConsole> | undefined;
  async function showConversationTarget(pane: HTMLElement): Promise<void> {
    await revealConversation(pane);
    input?.resumeFrom(pane);
  }
  let browserNotifications: ReturnType<typeof bindBrowserNotifications> | undefined;
  let nativeNotifications: NativeNotificationControls | undefined;
  let activityTarget: { flow: FlowClient; label: string; resourcesOnly?: true } | undefined;
  let approvalView: ApprovalView | undefined;
  let activityView: ActivityView | undefined;
  let interactionView: InteractionView | undefined;
  let overviewView: OverviewView | undefined;
  let noticeApproval: string | undefined;
  const approvalChanges = new EventTarget();
  const suggestionChanges = new EventTarget();
  const notifySuggestionState = () => suggestionChanges.dispatchEvent(new Event("change"));
  const overview = new FlowOverview((view) => {
    overviewView = view;
    presentOverview(view);
    notifySuggestionState();
  });
  bindOverviewActions({ refresh: () => overview.refresh(), visible: (value) => overview.visible(value) });
  const activity = new ExecutionActivity((view) => {
    activityView = view;
    presentActivity(view);
    input?.presentActivity(view);
    notifySuggestionState();
  }, storage);
  bindActivityActions({
    refresh: () => activity.refresh(),
    issue: (view, action) => activity.issue(view, action),
    retry: (view) => activity.retry(view),
  });
  const interactions = new InteractionActivity((view) => {
    interactionView = view;
    presentInteractions(view);
    notifySuggestionState();
  }, storage);
  bindInteractionActions({
    refresh: () => interactions.refresh(),
    check: (view) => interactions.check(view),
    dismissUnknown: (view) => interactions.dismissUnknown(view),
    issue: (view, id, kind, reply) => interactions.issue(view, id, kind, reply),
  });
  const approvals = new ApprovalActivity((view) => {
    approvalView = view;
    presentApprovals(view);
    if (!activeQuestion) input?.presentApprovals(view);
    approvalChanges.dispatchEvent(new Event("change"));
    if (view && !view.reading && noticeApproval && activityTarget?.flow.address.instance_id === noticeApproval) {
      noticeApproval = undefined;
      openApprovalQueue(view);
    }
  });
  bindApprovalActions({
    refresh: () => approvals.refresh(),
    review: (view, selection) => approvals.review(view, selection),
    dismiss: (view) => approvals.dismiss(view),
    issue: (view, action) => approvals.issue(view, action),
    denyAll: (view, stopTurn) => approvals.denyAll(view, stopTurn),
    check: (view) => approvals.check(view),
    dismissPending: (view) => approvals.dismissPending(view),
  });
  let attempt: AbortController | undefined;
  let recovery: { delay: number; alert: HTMLElement; timer?: number } | undefined;
  let read: AbortController | undefined;
  let page: Dtos["FlowListPage"] | undefined;
  let binding: Binding | undefined;
  let active: string | undefined;
  let conversation: ConversationDraftView | undefined;
  let paging = false;
  let activeQuestion: string | undefined;
  const focusChanges = new EventTarget();
  const questionDrafts = new QuestionDrafts(storage);
  const questionViews = new Map<string, { question: QuestionWindow; read?: AbortController }>();
  const windows = flowWindows(content.parentElement!, content, status, composer, (key) => {
    activeQuestion = key;
    input?.activate(key === undefined ? read : questionViews.get(key)?.read);
    if (!key) input?.presentApprovals(approvalView);
    if (key) fork.focusChanged();
    focusChanges.dispatchEvent(new Event("change"));
    syncActivity();
    const pane = windows.activeContent();
    if (pane) showConversationTarget(pane);
  });
  window.addEventListener("focus", () => focusChanges.dispatchEvent(new Event("change")), listener);
  let renewing: Promise<BrowserDeviceSession> | undefined;
  let foregroundCheck: Promise<void> | undefined;
  let pending: string | undefined;
  let invitation: string | undefined;
  const initialNotice = auth ? takeNotificationLink() : undefined;
  let notice: Notice | undefined = initialNotice ? { id: initialNotice } : undefined;
  let lookup: AbortController | undefined;
  let navigationRevision = 0;
  type PublishedFork = Extract<Dtos["ForkProgress"], { state: "ready" }>;
  const fork = mount(SessionFork, { target: document.body, props: {
    storage, paired: true,
    hasPending: (value) => { forkStatusButton.hidden = !value; },
    install: async (ready, request, signal) => {
      const source = binding;
      if (!source?.sessionFork || signal.aborted || request.review.observed.flow.session_id !== source.info.session_id) return false;
      const link = await source.client.forkInvitation({
        operation: { source: request.review.observed.flow, operation_id: request.operation_id },
        destination: ready.destination, activation: ready.activation,
      }, { signal });
      if (signal.aborted || binding !== source) return false;
      await connect(link, false, ready);
      return binding?.info.session_id === ready.destination.session_id && active === ready.destination.instance_id;
    },
    focusConversation: () => content.focus({ preventScroll: true }),
  } });
  forkStatusButton.addEventListener("click", () => fork.show(forkStatusButton), listener);
  let readingNativeNotice = false;
  let nativeReadRequested = false;
  let handledNativeTicket: string | undefined;
  let acknowledgingNativeTicket: string | undefined;

  if (auth && location.hash.startsWith("#pair=")) {
    invitation = location.href;
    history.replaceState(history.state, "", location.pathname + location.search);
  }

  function renewId(value?: string): string | undefined {
    try {
      if (value !== undefined) {
        pending = value || undefined;
        if (pending) localStorage.setItem(renewalKey, pending);
        else localStorage.removeItem(renewalKey);
      } else {
        const stored = localStorage.getItem(renewalKey);
        return stored ? canonicalUuid(stored) : undefined;
      }
    } catch { /* Keep the pending request in this tab when storage is unavailable. */ }
    return pending;
  }

  function exclusive<T>(work: () => Promise<T>, signal: AbortSignal = life.signal): Promise<T> {
    return navigator.locks?.request(renewalKey, { signal }, work) ?? work();
  }

  function grant(expected?: BrowserDeviceSession, signal: AbortSignal = life.signal): Promise<BrowserDeviceSession> {
    const browser = auth;
    if (!browser) throw new Error("Browser pairing is unavailable");
    if (renewing) return renewing.then((value) => { checkDevice(expected, value); return value; });
    const req = { signal };
    const work = exclusive(async () => {
      const current = await browser.me(req).catch((error: unknown) => {
        if (rejected(error)) return undefined;
        throw error;
      });
      if (current) checkDevice(expected, current);
      const previous = renewId();
      if (!previous && current && Date.parse(current.access_expires_at) > Date.now() + accessMargin) return current;
      if (!previous && !current && !expected && !wasPaired()) {
        throw new ClientError("http", "Browser is not paired", "not_applicable", 401);
      }
      const id = previous ?? crypto.randomUUID();
      renewId(id);
      try {
        let next = await browser.refresh(id, req);
        checkDevice(expected ?? current, next);
        renewId("");
        if (Date.parse(next.access_expires_at) <= Date.now()) {
          const retry = crypto.randomUUID();
          renewId(retry);
          next = await browser.refresh(retry, req);
          checkDevice(expected ?? current, next);
          renewId("");
        }
        return next;
      } catch (error) {
        if (rejected(error) || (error instanceof ClientError && error.kind === "source")) renewId("");
        throw error;
      }
    }, signal);
    renewing = work.finally(() => { renewing = undefined; });
    return renewing;
  }

  function feedback(text = "", busy = false, failed = false): void {
    status.classList.toggle("error", failed);
    status.replaceChildren(...(busy ? [node("span", "loading-mark")] : []), document.createTextNode(text));
  }

  function drawer(open: boolean): void {
    shell.classList.toggle("sidebar-open", narrow.matches && open);
    shell.classList.toggle("projects-collapsed", !narrow.matches && !open);
    sidebarToggle.setAttribute("aria-expanded", String(open));
  }

  function retire(): void {
    const previousBinding = binding;
    binding = undefined;
    if (previousBinding) {
      for (const { question } of questionViews.values()) question.flushDraft();
      previousBinding.lifetime.abort();
      windows.reset();
      questionViews.clear();
    }
    lookup?.abort();
    lookup = undefined;
    noticeApproval = undefined;
    const previous = read;
    read = undefined;
    previous?.abort();
    activityTarget = undefined;
    overview.select(undefined);
    overview.resourcesSupported(false);
    activity.disconnect();
    approvals.disconnect();
    interactions.disconnect();
    historyUI.controller.disconnect();
    fork.unbind(false);
    input?.activate();
    input?.destroy();
    input = undefined;
    browserNotifications?.destroy();
    browserNotifications = undefined;
    nativeNotifications?.destroy();
    nativeNotifications = undefined;
    drafts.clear();
    page = undefined;
    paging = false;
    active = undefined;
    conversation = undefined;
    syncWorkDetails();
    memory.clear();
    sessions.replaceChildren();
    tabs.replaceChildren();
    sidebar.removeAttribute("aria-busy");
    presentFlowMap(undefined);
    disconnectButton.hidden = true;
    refreshButton.hidden = true;
  }

  function pauseRecovery(): void {
    if (recovery?.timer === undefined) return;
    window.clearTimeout(recovery.timer);
    delete recovery.timer;
  }

  function clearRecovery(): void {
    pauseRecovery();
    recovery = undefined;
  }

  function wakeRecovery(): void {
    pauseRecovery();
    if (recovery && !attempt && document.visibilityState !== "hidden") void connect(undefined, true);
  }

  function scheduleRecovery(): void {
    if (!recovery || recovery.timer !== undefined || document.visibilityState === "hidden") return;
    recovery.timer = window.setTimeout(wakeRecovery, recovery.delay);
    recovery.delay = Math.min(recovery.delay * 2, maxRecoveryDelay);
  }

  function editInvitation(): void {
    if (!recovery) return;
    clearRecovery();
    attempt?.abort();
    attempt = undefined;
    if (binding && !binding.ready) retire();
    connectionState.textContent = "Disconnected";
    feedback();
  }

  let draftInvitation = "";

  function signedOut(reason?: string, retry = false, automatic = false, reload = false, unpairOption = false): void {
    clearRecovery();
    if (!retry) notice = undefined;
    retire();
    connectionState.textContent = "Disconnected";
    showSessionTitle("Shared Session");
    sidebarToggle.disabled = true;
    feedback();
    if (unpairOption) {
      const box = node("section", "empty");
      box.append(node("h2", "", "Couldn’t reach paired host"));
      const actionsBox = node("div", "empty-actions");
      const reconnect = action("Reconnect", "primary", () => void connect());
      const error = node("p", "dialog-error", reason || "Host unreachable.");
      error.setAttribute("role", "alert");
      if (automatic) recovery = { delay: firstRecoveryDelay, alert: error };
      let armed = false;
      const unpair = action("Unpair device", "", () => {
        if (!armed) {
          armed = true;
          unpair.textContent = "Confirm unpair";
          unpair.classList.add("danger");
          return;
        }
        void signOut();
      });
      actionsBox.append(reconnect, ...(reload ? [action("Reload page", "", () => location.reload())] : []), unpair);
      box.append(error, actionsBox);
      content.replaceChildren(box);
      return;
    }
    const box = node("section", "empty");
    box.append(node("h2", "", native ? "Pair this device" : "Pair this browser"));
    const form = node("form", "dialog-form device-pair");
    const field = node("input", "");
    field.type = "password";
    field.inputMode = "url";
    field.autocomplete = "off";
    field.spellcheck = false;
    field.required = invitation === undefined;
    field.placeholder = "https://…";
    field.setAttribute("aria-label", "Invitation link");
    if (!invitation && draftInvitation) field.value = draftInvitation;
    if (!invitation) form.append(field);
    const origin = node("p", "");
    origin.hidden = true;
    const syncOrigin = () => {
      try { origin.textContent = deviceInvitationOrigin(field.value.trim()); }
      catch { origin.textContent = ""; }
      origin.hidden = !origin.textContent;
    };
    field.addEventListener("input", () => {
      if (native) editInvitation();
      syncOrigin();
    });
    syncOrigin();
    if (!invitation) form.append(origin);
    const replacing = invitation !== undefined && !native && wasPaired();
    const pair = node("button", "primary", replacing ? "Replace pairing" : "Pair device");
    form.append(pair);
    if (replacing) {
      form.append(
        action("Keep current pairing", "", () => {
          invitation = undefined;
          void connect();
        }),
      );
    }
    if (native) {
      const scanError = node("p", "dialog-error");
      scanError.hidden = true;
      scanError.setAttribute("role", "alert");
      const scan = action("Scan QR code", "", () => {
        editInvitation();
        scan.disabled = true;
        scanError.hidden = true;
        void (async () => {
          try {
            const link = await native.scanInvitation();
            if (!link || !form.isConnected || pair.disabled) return;
            deviceInvitationOrigin(link);
            field.value = link;
            field.dispatchEvent(new Event("input"));
            pair.focus();
          } catch (error) {
            if (form.isConnected && !pair.disabled) {
              scanError.textContent = error instanceof ClientError ? "Scan an Atman invitation QR code." : errorMessage(error);
              scanError.hidden = false;
            }
          } finally { scan.disabled = false; }
        })();
      });
      form.append(scan, scanError);
    }
    if (reload) form.append(action("Reload page", "primary", () => location.reload()));
    if (retry) form.append(action("Reconnect", "", () => void connect()));
    if (reason) {
      const error = node("p", "dialog-error", reason);
      error.setAttribute("role", "alert");
      form.prepend(error);
      if (automatic) recovery = { delay: firstRecoveryDelay, alert: error };
    }
    if (replacing) {
      const notice = node(
        "p",
        "dialog-copy",
        "This browser is already paired on this origin. Pairing with this invitation will replace the existing pairing across tabs.",
      );
      form.prepend(notice);
    }
    if (invitation) form.prepend(node("p", "", location.host));
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      pair.disabled = true;
      pair.textContent = "Pairing…";
      const link = invitation ?? field.value.trim();
      draftInvitation = invitation ? "" : link;
      void connect(link);
    });
    box.append(form);
    content.replaceChildren(box);
  }

  function errorMessage(error: unknown): string {
    return error instanceof Error ? error.message : "Could not read the shared Session.";
  }

  function flowLabel(info: SharedSession, id: string, entry?: string | null): string {
    return id === info.default_flow ? "Main Flow" : entry || id.slice(0, 8);
  }

  function syncActivity(): void {
    const target = document.visibilityState === "hidden" || activeQuestion ? undefined : activityTarget;
    activity.select(target);
    approvals.select(target);
    interactions.select(target, conversation?.head());
    overview.select(binding?.overview && !activeQuestion ? activityTarget : undefined);
    syncWorkDetails();
  }

  function syncWorkDetails(): void {
    const details = document.visibilityState === "hidden" ? undefined : binding?.workDetails;
    presentUsage(details?.workUsage ? conversation?.latestUsage() : undefined);
    presentLogs(details?.workLogs ? conversation?.logs() : undefined);
  }

  function selectFlow(id: string): void {
    navigationRevision++;
    if (notice?.tap) acknowledgeNotice(notice.tap.ticket);
    setNotice(undefined);
    openFlow(id);
  }

  function setNotice(candidate: Notice | undefined): void {
    lookup?.abort();
    lookup = undefined;
    notice = candidate;
  }

  function acknowledgeNotice(ticket: string): void {
    const taps = native?.notificationTaps;
    if (!taps || acknowledgingNativeTicket === ticket) return;
    handledNativeTicket = ticket;
    acknowledgingNativeTicket = ticket;
    void taps.acknowledge(ticket).catch(() => {
      // Reading this ticket again retries the acknowledgement without reopening the Flow.
    }).finally(() => {
      if (acknowledgingNativeTicket === ticket) acknowledgingNativeTicket = undefined;
    });
  }

  async function discoverNativeNotice(): Promise<void> {
    const taps = native?.notificationTaps;
    if (!taps || life.signal.aborted) return;
    if (readingNativeNotice) { nativeReadRequested = true; return; }
    readingNativeNotice = true;
    const revision = navigationRevision;
    try {
      const tap = await taps.pending();
      if (life.signal.aborted || !tap) return;
      if (revision !== navigationRevision || tap.ticket === handledNativeTicket) {
        acknowledgeNotice(tap.ticket);
        return;
      }
      if (tap.ticket !== notice?.tap?.ticket) setNotice({ id: tap.notification_id, tap });
      void followNotification();
    } catch { /* The original tap remains available to read on return. */ }
    finally {
      readingNativeNotice = false;
      if (nativeReadRequested) {
        nativeReadRequested = false;
        void discoverNativeNotice();
      }
    }
  }

  async function followNotification(): Promise<void> {
    const current = binding;
    const candidate = notice;
    const hidden = () => native !== undefined && document.visibilityState === "hidden";
    if (!current?.ready || !candidate || lookup || hidden()) return;
    const ticket = new AbortController();
    lookup = ticket;
    const valid = () => binding === current && lookup === ticket;
    const finish = () => {
      notice = undefined;
      if (candidate.tap) acknowledgeNotice(candidate.tap.ticket);
    };
    try {
      if (native) await foregroundCheck;
      if (!valid() || hidden()) return;
      if (candidate.tap && candidate.tap.device_id !== current.device.id) { finish(); return; }
      const destination = await current.client.notification(candidate.id, { signal: ticket.signal });
      if (!valid() || hidden()) return;
      openFlow(destination.flow.instance_id, destination.kind === "approval_requested");
      finish();
    } catch (error) {
      if (valid() && !transientFailure(error)) finish();
    } finally {
      if (lookup === ticket) lookup = undefined;
    }
  }

  function openFlow(id: string, review = false, seed?: ConversationSeed): void {
    const source = binding;
    if (!source) return;
    noticeApproval = review && source.approvals ? id : undefined;
    if (narrow.matches) drawer(false);
    windows.main();
    if (active === id && read) {
      showConversationTarget(content);
      if (noticeApproval) approvals.refresh();
      return;
    }
    read?.abort();
    const view = new AbortController();
    read = view;
    view.signal.addEventListener("abort", () => linkState.release(view), { once: true });
    historyUI.controller.focusChanged();
    fork.focusChanged();
    active = id;
    conversation = undefined;
    activityTarget = undefined;
    syncActivity();
    const flow = source.client.flow(id);
    const key = `${flow.address.session_id}/${flow.address.instance_id}`;
    const cached = memory.get(id);
    const console = input;
    feedback("Loading conversation", true);
    showConversation(flow, content, (message, loading, failed) => {
      if (read === view && binding === source) feedback(message, loading, failed);
    }, view.signal, {
      projectRoot: source.info.project,
      targetLabel: page?.instances.find(row => row.flow.instance_id === id)?.entry || id.slice(0, 8),
      pauseWhenHidden: true,
      ...(seed ? { seed } : cached ? { cached } : {}),
      reading: { archive: reading, scope: source.device.id },
      active: () => read === view && binding === source && !activeQuestion,
      settingsFocus: focusChanges,
      ...(source.promptSuggestions ? {
        promptSuggestions: true,
        suggestionState: {
          changes: suggestionChanges,
          requireExecution: Boolean(source.execution),
          execution: () => read === view && activityTarget?.flow === flow && activityView?.key === key
            ? activityView.observed : undefined,
          goal: () => read === view && activityTarget?.flow === flow && overviewView?.key === key
            ? overviewView.snapshot?.goal : undefined,
          hasOpenInteraction: () => read === view && activityTarget?.flow === flow &&
            interactionView?.key.startsWith(`${key}/`)
            ? Boolean(interactionView.attention) : false,
        },
      } : {}),
      ...(source.live ? { live: true } : {}),
      ...source.workDetails,
      ...(source.images ? { images: true } : {}),
      ...(source.previewBlocks ? { previewBlock: true } : {}),
      ...(source.previewInteract ? { previewInteract: true } : {}),
      ...(source.history ? { history: historyUI.controller } : {}),
      ...(source.sessionFork ? { fork: (intent, trigger, current, after) => fork.show(trigger, {
        flow, intent, after, label: flowLabel(source.info, id, page?.instances.find(row => row.flow.instance_id === id)?.entry),
        current: () => binding === source && read === view && !view.signal.aborted && !activeQuestion && current(),
      }) } : {}),
      ...(source.questions ? { askQuestion: (page) => openQuestion(source, flow, page, view) } : {}),
      ...(source.inbox ? { inbox: source.inbox } : {}),
      ...(console ? {
        deviceInput: true,
        ...(source.device.scope.image_input ? { deviceImageInput: true } : {}),
        draftFor: (page: Dtos["ConversationPage"]) => drafts.get(source.device.id, flow.address, page),
        console: (snapshot, actions) => console.publish(view, snapshot, actions),
        ...(source.modelSettings ? { preferenceReceipt: { archive: preferences, scope: source.device.id } } : {}),
      } : {}),
      linkDown: (down) => linkState.mark(view, down),
      executionChanged: () => {
        activity.invalidate(flow);
        approvals.invalidate(flow);
        overview.invalidate(flow);
        if (read === view && binding === source && source.interactions) {
          interactions.select(document.visibilityState === "hidden" ? undefined : activityTarget, conversation?.head());
          interactions.invalidate(flow);
        }
        if (read === view && binding === source && source.workDetails) syncWorkDetails();
      },
      ...(source.approvals ? {
        approvals: {
          changes: approvalChanges,
          current: () => read === view && activityTarget?.flow === flow ? approvalView : undefined,
          review: (observed, request, trigger, entry) => {
            if (read !== view || binding !== source) return;
            const next = entry === "workflow" ? approvals.reviewRequest(flow, observed, request) : approvals.reviewTool(flow, observed, request);
            if (next) openApprovals(next, trigger);
          },
        },
      } : {}),
      verified: (verified) => {
        if (read !== view || binding !== source) return;
        conversation = verified;
        savedFlow(storage, source.key, id);
        if (source.approvals || source.execution || source.interactions || source.overview) {
          const entry = page?.instances.find(({ flow }) => flow.instance_id === id);
          activityTarget = { flow, label: flowLabel(source.info, id, entry?.entry),
            ...(source.overview === "resources" ? { resourcesOnly: true } : {}) };
          syncActivity();
        }
      },
      retain: (cachedPage) => {
        if (binding !== source) return;
        memory.delete(id);
        memory.set(id, cachedPage);
        const oldest = memory.keys().next().value;
        if (memory.size > 4 && oldest !== undefined) memory.delete(oldest);
      },
    });
    console?.activate(view);
    directory();
    showConversationTarget(content);
  }

  function openQuestion(source: Binding, flow: FlowClient, displayed: Dtos["ConversationPage"], origin: AbortController): void {
    if (binding !== source || read !== origin || origin.signal.aborted || !source.questions || !input) return;
    const key = `${source.device.id}/${flow.address.instance_id}/${displayed.head.branch}`;
    let held = questionViews.get(key);
    if (!held || held.question.retired) {
      const archive = bindDraft(source.device.id, flow.address, displayed);
      held = { question: new QuestionWindow(flow, { source: displayed.source, head: displayed.head }, source.lifetime.signal,
        archive ? { drafts: questionDrafts, binding: archive } : undefined, source.questions) };
      questionViews.set(key, held);
    }
    const entry = held;
    const console = input;
    if (!windows.open(key, "Quick Ask", (pane, status) => {
      const reader = new AbortController();
      entry.read = reader;
      const signal = reader.signal;
      const current = () => binding === source && activeQuestion === key && !signal.aborted;
      const question = entry.question;
      question.mount(pane, status, signal, (snapshot, actions) => console.publish(reader, snapshot, actions),
        async (answer, available) => {
          const target = conversation;
          const sourceRead = read;
          if (!target || !sourceRead || active !== flow.address.instance_id) return "Open the source Flow to bring this answer.";
          const valid = () => current() && read === sourceRead && !sourceRead.signal.aborted && available();
          const destination = await target.check();
          if (!valid()) return;
          if (!destination) return "Could not read the source branch.";
          const head = destination.head;
          if (head.branch !== question.source.head.branch) {
            const name = flowLabel(source.info, flow.address.instance_id);
            if (!await confirmQuestionBring(name, head.branch, answer, AbortSignal.any([signal, sourceRead.signal])) || !valid()) return;
            const verified = await target.check();
            if (!valid()) return;
            if (!sameHistoryHead(verified?.head, head)) return "Source branch changed again. Review the target again.";
          }
          const issue = target.appendQuote(head, answer);
          if (issue) return issue;
          windows.main();
          showConversationTarget(content);
          composer.querySelector<HTMLTextAreaElement>("textarea[aria-label='Message']")?.focus({ preventScroll: true });
        },
        async (publication, carried, position) => {
          if (!current() || publication.flow.session_id !== source.info.session_id) return false;
          const saved = source.client.flow(publication.flow.instance_id);
          const { result } = await saved.conversation({
            include_source_parts: true,
            ...(source.workDetails?.workDiffs ? { include_work_diffs: true } : {}),
            ...(source.workDetails?.workLogs ? { include_work_logs: true } : {}),
          }, { signal });
          if (!current()) return false;
          if (result.state !== "ready" || !await includesReceipt(saved, result.page.source.cursor, publication.destination, signal))
            throw new Error("Saved Flow is missing the original question receipt.");
          if (!current()) return false;
          if (carried.text || carried.attachments) {
            const target = drafts.get(source.device.id, saved.address, result.page);
            if (target.text || target.attachments || target.pending || target.busy)
              throw new Error("The saved Flow already has a draft. This question still holds its draft.");
            target.text = carried.text;
            if (carried.attachments) target.attachments = carried.attachments;
            target.edit++;
            const savedDraft = target.persist?.();
            target.attachmentsMemoryOnly = Boolean(carried.attachments) && savedDraft !== "saved";
            if (savedDraft !== "saved") target.feedback = "The draft is available until reload.";
            target.changes.dispatchEvent(new Event("change"));
          }
          const { followingTail, scrollTop } = position();
          openFlow(saved.address.instance_id, false, { page: result.page, followingTail });
          if (!followingTail) content.scrollTop = scrollTop;
          windows.close(key);
          void loadDirectory();
          return true;
        }, { active: current, changes: focusChanges });
      return () => {
        reader.abort();
        delete entry.read;
        question.close();
        if (!question.remains) questionViews.delete(key);
      };
    })) {
      if (!entry.question.remains) questionViews.delete(key);
      feedback("Close a Quick Ask panel to open another.", false, true);
      return;
    }
    const target = windows.activeContent();
    if (target) showConversationTarget(target);
  }

  function directory(): void {
    if (!binding || !page) return;
    const current = binding;
    const { info } = current;
    const entries = page.instances;
    const focused = tabs.contains(document.activeElement) ? (document.activeElement as HTMLElement).dataset.instance : undefined;
    const label = (row: Dtos["FlowListEntry"]) => flowLabel(info, row.flow.instance_id, row.entry);
    const choices = entries.map((row) => {
      const choice = action(label(row), "flow-tab", () => selectFlow(row.flow.instance_id));
      choice.disabled = row.unavailable != null;
      choice.dataset.instance = row.flow.instance_id;
      choice.setAttribute("aria-pressed", String(active === row.flow.instance_id));
      if (row.flow.instance_id === info.default_flow) {
        choice.title = "Session default";
        choice.append(document.createTextNode(" · Default"));
      }
      return choice;
    });
    tabs.replaceChildren(...choices);
    if (focused) choices.find((choice) => choice.dataset.instance === focused)?.focus({ preventScroll: true });
    if (page.next) tabs.append(action("More Flows", "flow-tab", () => void loadDirectory(true)));
    const selected = entries.find(row => row.flow.instance_id === active);
    if (current.defaultFlow && selected && !selected.archived && selected.unavailable == null &&
        selected.flow.instance_id !== info.default_flow) {
      const id = selected.flow.instance_id;
      const set = action("Set as default", "flow-default-action", () => void setDefaultFlow(current, id));
      set.dataset.instance = "default";
      set.disabled = current.defaultFlowPending === true;
      tabs.append(set);
    }
    if (selected && focused === "default") choices.find(choice => choice.dataset.instance === active)?.focus({ preventScroll: true });
    presentFlowMap({
      session: info.session_id,
      ...(active ? { selected: { session_id: info.session_id, instance_id: active } } : {}),
      entries: entries.map((row) => ({ address: row.flow, title: label(row), archived: row.archived,
        unavailable: row.unavailable != null, ...(row.map ? { phase: row.map.phase, paused: row.map.paused,
          ...(row.map.parent ? { parent: row.map.parent } : {}) } : {}) })),
      hasRelations: entries.some((row) => row.map != null),
      refresh: () => { void loadDirectory(); },
      ...(page.next ? { more: () => loadDirectory(true) } : {}),
      onOpen: (address) => { if (binding?.info.session_id === address.session_id) selectFlow(address.instance_id); },
    });
  }

  async function setDefaultFlow(source: Binding, id: string): Promise<void> {
    if (binding !== source || active !== id || tabs.inert || source.defaultFlowPending) return;
    source.defaultFlowPending = true;
    const trigger = tabs.querySelector<HTMLButtonElement>(".flow-default-action");
    if (trigger) trigger.disabled = true;
    try {
      const { result } = await source.client.selectDefaultFlow(id, { signal: source.lifetime.signal });
      if (binding !== source) return;
      source.info = { ...source.info, default_flow: result.default_flow ?? null };
      if (result.default_flow === id) feedback("Session default Flow updated.");
      else feedback("The Session default Flow changed again.", false, true);
    } catch (error) {
      if (binding !== source) return;
      const latest = await source.client.session({ signal: source.lifetime.signal }).catch(() => undefined);
      if (binding !== source) return;
      if (latest) source.info = latest;
      if (latest?.default_flow === id) feedback("Session default Flow updated.");
      else feedback(errorMessage(error), false, true);
    } finally {
      delete source.defaultFlowPending;
      if (binding === source) directory();
    }
  }

  async function loadDirectory(older = false, opening?: AbortSignal): Promise<void> {
    const current = binding;
    const previous = page;
    if (!current || paging || (older && !previous?.next)) return;
    paging = true;
    sidebar.setAttribute("aria-busy", "true");
    try {
      const { result } = await current.client.flows({ ...(older && previous?.next ? { before: previous.next } : {}), limit: 50 },
        opening ? { signal: opening } : listener);
      if (binding !== current) return;
      page = older && previous ? mergeFlowPages(previous, result) : result;
      if (!page) {
        paging = false;
        return void loadDirectory();
      }
      if (!active) {
        const preferred = savedFlow(storage, current.key);
        const validPreferred = preferred && page.instances.some((item) => item.flow.instance_id === preferred && item.unavailable == null)
          ? preferred : undefined;
        const open = validPreferred ?? current.info.default_flow ?? page.instances.find((item) => item.unavailable == null)?.flow.instance_id;
        if (open) openFlow(open);
        else {
          const emptyBox = node("section", "empty");
          emptyBox.append(
            node("p", "", "This Session has no Flows yet."),
            action("Refresh", "primary", () => void loadDirectory()),
          );
          content.replaceChildren(emptyBox);
        }
      }
      directory();
    } catch (error) {
      if (opening) throw error;
      if (binding === current) feedback(errorMessage(error), false, true);
    } finally {
      if (binding === current) { paging = false; sidebar.removeAttribute("aria-busy"); }
    }
  }

  async function connect(link?: string, automatic = false, expectedFork?: PublishedFork): Promise<void> {
    const previous = binding;
    const connectionLabel = connectionState.textContent;
    if (link) setNotice(undefined);
    if (!automatic) clearRecovery();
    attempt?.abort();
    const ticket = new AbortController();
    attempt = ticket;
    const signal = AbortSignal.any([life.signal, ticket.signal]);
    const valid = () => !signal.aborted && attempt === ticket;
    connectionState.textContent = "Connecting…";
    feedback("Connecting", true);
    try {
      let current: Binding | undefined;
      const isCurrent = () => current !== undefined && binding === current;
      const guarded: (send: Fetch) => Fetch = (send) => async (url, init) => {
        if (!isCurrent() || init?.signal?.aborted) throw new DOMException("Device view retired", "AbortError");
        try {
          await foregroundCheck;
          if (!isCurrent() || init?.signal?.aborted) throw new DOMException("Device view retired", "AbortError");
          let response = await send(url, init);
          if (isCurrent() && response.status === 401 && !native) {
            await revalidate();
            if (!isCurrent() || init?.signal?.aborted) throw new DOMException("Device view retired", "AbortError");
            response = await send(url, init);
          }
          if (isCurrent() && response.status === 401) {
            wasPaired(false);
            signedOut("Device access expired or was revoked. Open a new invitation.");
          } else if (isCurrent() && response.status === 409) {
            await revalidate();
          }
          return response;
        } catch (error) {
          if (isCurrent() && (rejected(error) || (error instanceof ClientError && error.kind === "source"))) {
            const isSourceConflict = error instanceof ClientError && error.kind === "source";
            if (!isSourceConflict) wasPaired(false);
            signedOut(
              rejected(error) ? "Device access expired or was revoked. Open a new invitation." : errorMessage(error),
              isSourceConflict,
            );
          }
          throw error;
        }
      };
      let client: PairedDeviceClient;
      let open: SharedSession;
      let revalidate: () => Promise<void>;
      if (native) {
        if (link) await native.beforePair?.(signal);
        if (!valid()) return;
        const paired = link ? await native.session.pair(deviceInvitationOrigin(link), link, {
          signal, ...(expectedFork ? { expectedSession: expectedFork.destination.session_id } : {}),
        }) : await native.session.resume({ signal });
        if (!valid()) return;
        if (!paired) { signedOut(); return; }
        client = paired;
        open = await client.session({ signal });
        revalidate = async () => {
          const next = await native.session.resume(listener);
          if (next !== paired) throw new ClientError("source", "Device pairing changed. Reconnect to open the new Session.");
        };
      } else if (auth) {
        const browser = auth;
        let credentials = link ? await exclusive(async () => {
          const previous = await browser.me({ signal }).catch((error: unknown) => {
            if (rejected(error)) return undefined;
            throw error;
          });
          try {
            const paired = await browser.pair(link, { signal });
            renewId("");
            return paired;
          } catch (error) {
            if (error instanceof ClientError && error.outcome === "unknown" && !rejected(error)) {
              const installed = await browser.me({ signal }).catch(() => undefined);
              if (installed && installed.device.id !== previous?.device.id) return installed;
            }
            throw error;
          }
        }, signal) : await grant(undefined, signal);
        if (!valid()) return;
        wasPaired(true);
        draftInvitation = "";
        if (link) invitation = undefined;
        open = await browser.session(credentials, { signal });
        revalidate = async () => { credentials = await grant(credentials); };
        client = browser.connect(credentials, guarded(async (url, init) => {
          if (Date.parse(credentials.access_expires_at) <= Date.now() + accessMargin) await revalidate();
          if (!isCurrent() || init?.signal?.aborted) throw new DOMException("Device view retired", "AbortError");
          return fetch(url, init);
        }));
      } else return;
      if (!valid()) return;
      if (expectedFork && open.session_id !== expectedFork.destination.session_id)
        throw new Error("The pairing belongs to another Session.");
      const device = client.device;
      retire();
      current = { device, info: open, client, revalidate, key: `atman.device.flow.${device.id}.${open.session_id}`, lifetime: new AbortController() };
      binding = current;
      const permission = device.scope.permission;
      const capabilities = await client.capabilities({ signal });
      if (!valid() || binding !== current) return;
      const supports = (name: keyof typeof methods) => {
        const supported = capabilities.methods[name];
        const expected = methods[name];
        return supported?.revision === expected.revision && supported.request_schema === expected.request_schema &&
          supported.response_schema === expected.response_schema;
      };
      if (supports("flow.conversation_image")) current.images = true;
      if (supports("flow.preview_block")) current.previewBlocks = true;
      if (device.scope.live_output && supports("flow.drafts")) current.live = true;
      if (device.scope.work_details) {
        current.workDetails = {
          artifacts: supports("flow.conversation_artifact"),
          workDiffs: supports("flow.conversation_diff"),
          workLogs: supports("flow.conversation_log"),
          workUsage: supports("flow.conversation_usage"),
          workWorkflow: supports("flow.conversation_workflow"),
        };
      }
      const canControl = device.scope.execution_control === true && supports("flow.control");
      if (supports("flow.execution")) {
        current.execution = true;
        activity.connect(device.id, canControl);
      }
      if ((device.scope.overview || device.scope.overview_details) && supports("flow.overview_resources")) {
        current.overview = device.scope.overview_details && supports("flow.overview") ? "full" : "resources";
        overview.resourcesSupported(true);
      }
      if (device.scope.default_flow && supports("session.select_flow")) current.defaultFlow = true;
      if (device.scope.interactions && supports("flow.interactions")) {
        current.interactions = true;
        interactions.connect(device.id, signal, supports("flow.interaction_reply") && supports("flow.interaction_status"),
          supports("flow.compact_result"));
      }
      if ((permission === "send" || permission === "send_and_approve") && supports("flow.submit") && supports("flow.input_status")) {
        input = sharedConsole(composer, openApprovals);
        const available = (name: string) => supports(name as keyof typeof methods);
        if (supports("flow.prompt_suggestion")) current.promptSuggestions = true;
        if (current.previewBlocks && supports("flow.preview_interact")) current.previewInteract = true;
        if (device.scope.quick_ask && questionMethods.every(available)) {
          current.questions = {
            stop: questionStopMethods.every(available), refresh: questionRefreshMethods.every(available),
            keep: questionKeepMethods.every(available), models: questionModelMethods.every(available),
            live: available(questionLiveMethod), images: available(questionImageMethod),
            promptSuggestions: available(questionPromptSuggestionMethod),
            device: { imageInput: device.scope.image_input === true },
          };
        }
        if (device.scope.model_settings && (["flow.composer", "flow.composer.prepare", "flow.composer.preference.set",
          "flow.composer.preference.status"] as const).every(supports)) {
          current.modelSettings = true;
          preferences.connect(device.id);
        }
        if (supports("flow.inbox")) {
          current.inbox = { pending: new Map(), edits: supports("flow.inbox_edit"), insertion: device.scope.inbox_insert === true };
        }
      }
      if ((permission === "approve" || permission === "send_and_approve") && supports("flow.approval_queue") &&
          supports("flow.approval_apply") && supports("flow.approval_status")) {
        current.approvals = true;
        approvals.connect(new ApprovalReceipts(device.id, open.session_id, storage));
      }
      if (device.scope.session_fork && (["flow.fork_source_review", "session.fork_create", "session.fork_status"] as const).every(supports)) {
        current.sessionFork = true;
        fork.bind({
          flow: (address) => {
            if (address.session_id !== current?.info.session_id) throw new Error("Fork belongs to another Session.");
            return client.flow(address.instance_id);
          },
          scope: device.id,
          signal: current.lifetime.signal,
        });
      }
      if (device.scope.history && (["flow.history_branches", "flow.history_review", "flow.history_begin",
        "flow.history_stop", "flow.history_apply", "flow.history_abort", "flow.history_status"] as const).every(supports)) {
        current.history = true;
        historyUI.controller.connect(device.id, signal, input !== undefined && supports("flow.history_recover_input"));
      }
      if (expectedFork) {
        const destination = client.flow(expectedFork.destination.instance_id);
        const { result } = await destination.conversation({
          include_source_parts: true,
          ...(current.workDetails?.workDiffs ? { include_work_diffs: true } : {}),
          ...(current.workDetails?.workLogs ? { include_work_logs: true } : {}),
        }, { signal });
        if (!valid() || binding !== current) return;
        if (result.state !== "ready" ||
            !await includesReceipt(destination, result.page.source.cursor, expectedFork.activation, signal))
          throw new Error("The new Session is missing its published Fork receipt.");
        if (!valid() || binding !== current) return;
        openFlow(expectedFork.destination.instance_id, false, { page: result.page, followingTail: true });
      }
      await loadDirectory(false, signal);
      if (!valid() || binding !== current) return;
      clearRecovery();
      disconnectButton.hidden = false;
      refreshButton.hidden = false;
      sidebarToggle.disabled = false;
      const title = open.title || "Shared Session";
      showSessionTitle(title, open.project);
      document.title = `${title} · atman`;
      connectionState.textContent = input || current.approvals || current.interactions || (current.execution && canControl)
        ? "Connected" : "Read only";
      const row = action("", "session-row", () => { if (narrow.matches) drawer(false); showConversationTarget(content); });
      const marker = node("span", "session-marker");
      marker.dataset.bar = "current";
      row.append(marker, node("span", "session-title", title));
      row.setAttribute("aria-current", "true");
      sessions.replaceChildren(...(open.project ? [node("p", "sidebar-message", open.project)] : []), row);
      if (!active) feedback();
      current.ready = true;
      if (client.webPush) browserNotifications = bindBrowserNotifications(settingsButton, client.webPush);
      if (native) nativeNotifications = native.bindNotifications?.(settingsButton, client);
      if (native) void discoverNativeNotice();
      else void followNotification();
    } catch (error) {
      if (valid()) {
        if (expectedFork && binding === previous) {
          connectionState.textContent = connectionLabel;
          feedback();
          throw error;
        }
        const previouslyPaired = !native && wasPaired();
        if (link && rejected(error)) {
          invitation = undefined;
          draftInvitation = "";
        }
        if (!link && rejected(error)) wasPaired(false);
        const isCapabilityMismatch = error instanceof ClientError && error.kind === "capability";
        const reason = rejected(error)
          ? (link
              ? "The invitation is expired or already used."
              : (native || previouslyPaired)
                ? "Device access expired or was revoked. Open a new invitation."
                : undefined)
          : isCapabilityMismatch
            ? `${errorMessage(error)} Reload the page to load the updated web client.`
            : errorMessage(error);
        const recover = !link && transientFailure(error);
        const keepPairedReachability = !link && !rejected(error) && !isCapabilityMismatch && (Boolean(native) || previouslyPaired);
        if (recover && recovery) {
          retire();
          connectionState.textContent = "Disconnected";
          feedback();
          recovery.alert.textContent = reason ?? "";
        } else {
          signedOut(reason, !rejected(error) && !link && !isCapabilityMismatch, recover, isCapabilityMismatch, keepPairedReachability);
        }
      }
    } finally {
      if (attempt === ticket) {
        attempt = undefined;
        scheduleRecovery();
      }
    }
  }

  async function signOut(): Promise<void> {
    const current = binding;
    if (!current || disconnectButton.disabled) return;
    disconnectButton.disabled = true;
    try {
      if (native) {
        await nativeNotifications?.beforeSignOut();
        if (binding !== current || life.signal.aborted) return;
        await native.session.signOut();
      }
      else if (auth) {
        const notifications = browserNotifications;
        const browser = auth;
        await notifications?.beforeSignOut().catch(() => {});
        if (binding !== current || life.signal.aborted) return;
        await exclusive(async () => {
          await browser.signOut({ ...listener, deviceId: current.device.id });
          renewId("");
          wasPaired(false);
        });
      }
      if (!life.signal.aborted) signedOut();
    } catch (error) {
      if (binding !== current) return;
      if (!native && error instanceof ClientError && error.status === 409) signedOut(pairingChanged, true);
      else feedback(errorMessage(error), false, true);
    } finally { disconnectButton.disabled = false; }
  }

  async function verifyOnReturn(): Promise<void> {
    const current = binding;
    if (!current?.ready || document.visibilityState === "hidden") return;
    try {
      await current.revalidate();
      if (binding === current) void (nativeNotifications ?? browserNotifications)?.check();
    } catch (error) {
      if (binding !== current) return;
      if (rejected(error) || (error instanceof ClientError && error.kind === "source")) {
        const isSourceConflict = error instanceof ClientError && error.kind === "source";
        if (!isSourceConflict) wasPaired(false);
        signedOut(
          rejected(error) ? "Device access expired or was revoked. Open a new invitation." : errorMessage(error),
          isSourceConflict,
        );
      }
    }
  }

  search.hidden = true;
  composer.hidden = true;
  sidebarToggle.disabled = true;
  sidebar.setAttribute("aria-label", "Shared Session");
  const heading = sidebar.querySelector(".sidebar-title");
  if (heading) heading.textContent = "Session";
  sidebarToggle.setAttribute("aria-label", "Shared Session");
  sidebarToggle.title = "Shared Session";
  disconnectButton.setAttribute("aria-label", "Sign out");
  disconnectButton.title = "Sign out";
  refreshButton.setAttribute("aria-label", "Refresh shared Session");
  refreshButton.title = "Refresh shared Session";
  disconnectButton.hidden = true;
  refreshButton.hidden = true;
  narrow.addEventListener("change", () => drawer(!narrow.matches), listener);
  sidebarToggle.addEventListener("click", () => drawer(sidebarToggle.getAttribute("aria-expanded") !== "true"), listener);
  let signOutArmTimer: number | undefined;
  const resetSignOutArm = () => {
    if (signOutArmTimer !== undefined) {
      window.clearTimeout(signOutArmTimer);
      signOutArmTimer = undefined;
    }
    delete disconnectButton.dataset.armed;
    disconnectButton.setAttribute("aria-label", "Sign out");
    disconnectButton.title = "Sign out";
  };
  life.signal.addEventListener("abort", resetSignOutArm, { once: true });
  disconnectButton.addEventListener("blur", resetSignOutArm, listener);
  disconnectButton.addEventListener("click", () => {
    if (disconnectButton.dataset.armed === "true") {
      resetSignOutArm();
      void signOut();
      return;
    }
    disconnectButton.dataset.armed = "true";
    disconnectButton.setAttribute("aria-label", "Confirm sign out");
    disconnectButton.title = "Tap again to sign out";
    feedback("Tap Sign out again to confirm.");
    signOutArmTimer = window.setTimeout(resetSignOutArm, 4000);
  }, listener);
  refreshButton.addEventListener("click", () => {
    if (native) void discoverNativeNotice();
    else void followNotification();
    void loadDirectory();
    void conversation?.check().catch(() => { /* The conversation already presents its read error. */ });
    overview.refresh();
    activity.refresh();
    approvals.refresh();
    interactions.refresh();
    void (nativeNotifications ?? browserNotifications)?.check();
  }, listener);
  if (auth) {
    window.addEventListener("hashchange", () => {
      const id = takeNotificationLink();
      if (id) { setNotice({ id }); void followNotification(); }
    }, listener);
    window.addEventListener("online", () => void followNotification(), listener);
  }
  if (native?.notificationTaps) {
    const taps = native.notificationTaps;
    const wake = () => void discoverNativeNotice();
    window.addEventListener("online", wake, listener);
    void taps.watch(wake).then(unwatch => {
      if (life.signal.aborted) void unwatch().catch(() => {});
      else life.signal.addEventListener("abort", () => void unwatch().catch(() => {}), { once: true });
    }).finally(wake).catch(() => {});
  }
  window.addEventListener("online", wakeRecovery, listener);
  document.addEventListener("visibilitychange", () => {
    overview.documentVisibilityChanged();
    if (document.visibilityState === "hidden") {
      for (const { question } of questionViews.values()) question.flushDraft();
    }
    if (document.visibilityState !== "hidden") {
      wakeRecovery();
      const check = verifyOnReturn();
      foregroundCheck = check;
      void check.finally(() => {
        if (foregroundCheck !== check) return;
        foregroundCheck = undefined;
        if (native) void discoverNativeNotice();
      });
    } else pauseRecovery();
    syncActivity();
  }, listener);
  drawer(!narrow.matches);
  if (authInitError) {
    connectionState.textContent = "Disconnected";
    showSessionTitle("Shared Session");
    const box = node("section", "empty");
    box.append(
      node("h2", "", "HTTPS required"),
      node("p", "dialog-error", `${authInitError} Open this paired workbench over HTTPS.`),
    );
    content.replaceChildren(box);
  } else if (invitation) signedOut();
  else void connect();
  return () => { life.abort(); clearRecovery(); attempt?.abort(); retire(); windows.destroy(); void unmount(fork); historyUI.destroy(); };
}

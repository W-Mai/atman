import { createProjectHub, type HubChange } from "./project-hub.ts";
import { createLinkState } from "./link-state.ts";
import { mediaRailDrawer } from "./shell-layout.ts";
import { ageLabel, barHint, sessionBar } from "./session-state.ts";
import { collectCommands, usable } from "./command-menu.ts";
import { confirmQuestionBring, includesReceipt } from "./conversation-target.ts";
import {
  AtmanClient,
  ClientError,
  HttpClient,
  canonicalUuid,
  contract,
  cursorId,
  decodeDto,
} from "../src/index.ts";
import type { Dtos, FlowClient } from "../src/index.ts";
import { mount, unmount } from "svelte";
import HistoricalSessions from "./HistoricalSessions.svelte";
import SessionEditor from "./SessionEditor.svelte";
import SessionFork from "./SessionFork.svelte";
import WorkspacePicker from "./WorkspacePicker.svelte";
import LandingConsole, { type LandingConsoleState } from "./LandingConsole.svelte";
import { deriveLandingSessionTitle } from "./landing-title.ts";
import DeviceManager from "./DeviceManager.svelte";
import { deviceAdmin } from "./device-admin.ts";
import { hostCatalogApi } from "./host-catalog.ts";
import { sameHistoryHead } from "./history-controller.ts";
import { historyDialog } from "./history-dialog.ts";
import { showConversation } from "./conversation.ts";
import { FlowOverview, type OverviewView } from "./flow-overview.ts";
import { ExecutionActivity, type ActivityView } from "./execution-activity.ts";
import { ApprovalActivity } from "./approval-activity.ts";
import { InteractionActivity, type InteractionView } from "./interaction-activity.ts";
import type { ApprovalView } from "./approval-activity.ts";
import type { HostSettingsTarget } from "./host-settings.ts";
import { chooseTheme, currentChoice, type ThemeChoice } from "./theme.ts";
import { flowWindows } from "./flow-windows.ts";
import { ProjectPreviews } from "./project-previews.ts";
import { clearPreviewBlockCache } from "./preview-blocks.ts";
import { ProjectDirectory } from "./project-directory.ts";
import { redact } from "./tool-safe.ts";
import type { InboxControls } from "./inbox.ts";
import { sharedConsole } from "./shared-console.ts";
import type { ConversationDraftView, ConversationMemory, ConversationSeed } from "./conversation.ts";
import { ConversationReading } from "./conversation-reading.ts";
import { SessionCatalog, initialFlow, mergeFlowPages } from "./session-catalog.ts";
import type { SessionEdition } from "./session-catalog.ts";
import type { WorkbenchElements } from "./shell-elements.ts";
import { PreferenceReceipts } from "./preference-editor.ts";
import { bindDraft, ConversationDrafts, tabStorage, type DraftContent } from "./tab-drafts.ts";
import { QuestionWindow, questionImageMethod, questionKeepMethods, questionLiveMethod, questionMethods, questionModelMethods, questionPromptSuggestionMethod, questionRefreshMethods, questionStopMethods } from "./question-window.ts";
import { setPromptSuggestionHostSync, syncPromptSuggestionFromHost } from "./prompt-suggestion-display.ts";
import { QuestionDrafts } from "./question-drafts.ts";
import { showCutPath } from "./path-cut.ts";
import { sortControl } from "./rail-sort.ts";

function element<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className = "",
  text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = text;
  return node;
}

function button(
  text: string,
  label: string,
  action: () => void,
  className = "",
): HTMLButtonElement {
  const node = element("button", className, text);
  node.type = "button";
  node.setAttribute("aria-label", label);
  node.title = label;
  node.addEventListener("click", action);
  return node;
}

function sidebarSessionRows<Row>(rows: readonly Row[], isOpen: (row: Row) => boolean): Row[] {
  const open: Row[] = [];
  const recent: Row[] = [];
  for (const row of rows) {
    if (isOpen(row)) open.push(row);
    else if (recent.length < 5) recent.push(row);
  }
  return [...open, ...recent];
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : "Request failed";
}

export function bindWorkbench(elements: WorkbenchElements): () => void {
  const link = createLinkState(elements.connectionState);
  const {
    shell,
    sidebarToggle,
    connectionState,
    sidebar,
    sessions,
    search,
    showSessionTitle,
    tabs,
    content,
    composer,
    status,
    hostButton,
    disconnectButton,
    settingsButton,
    devicesButton, indexedHistoryButton,
    forkStatusButton,
    allProjectsButton,
    newProjectButton,
    refreshButton,
    openProjectsHub,
    presentOverview,
    presentFlowMap,
    presentFlowHub,
    presentHostSettings,
    bindOverviewActions,
    showConversationTarget: revealConversation,
    presentActivity, presentTerminals,
    presentUsage,
    presentLogs,
    bindActivityActions,
    openApprovals,
    presentApprovals,
    bindApprovalActions,
    presentInteractions,
    bindInteractionActions,
  } = elements;

  let overviewView: OverviewView | undefined;
  let activityView: ActivityView | undefined;
  let interactionView: InteractionView | undefined;
  const suggestionChanges = new EventTarget();
  const notifySuggestionState = () => suggestionChanges.dispatchEvent(new Event("change"));

  const overview = new FlowOverview((view) => {
    overviewView = view;
    presentOverview(view);
    notifySuggestionState();
  }, flow => goalPanelSupported ? () => {
    const key = flow.address.session_id + "/" + flow.address.instance_id;
    const control = [...shell.querySelectorAll<HTMLButtonElement>("[data-active-pane] [data-command=goal]")].find(node => node.dataset.flow === key);
    control?.click();
  } : undefined);
  bindOverviewActions({ refresh: () => overview.refresh(), visible: (value) => overview.visible(value) });
  const activity = new ExecutionActivity((view) => {
    activityView = view;
    presentActivity(view);
    input.presentActivity(view);
    notifySuggestionState();
  }, tabStorage());
  bindActivityActions({
    refresh: () => activity.refresh(),
    issue: (view, action) => activity.issue(view, action),
    retry: (view) => activity.retry(view),
  });

  const input = sharedConsole(composer, openApprovals);
  let approvalView: ApprovalView | undefined;
  const approvalChanges = new EventTarget();
  const approvals = new ApprovalActivity((view) => {
    approvalView = view;
    presentApprovals(view);
    input.presentApprovals(view);
    approvalChanges.dispatchEvent(new Event("change"));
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
  const interactions = new InteractionActivity((view) => {
    interactionView = view;
    presentInteractions(view);
    notifySuggestionState();
  }, tabStorage());
  bindInteractionActions({
    startCompact: view => interactions.startCompact(view),
    refresh: () => interactions.refresh(),
    check: (view) => interactions.check(view),
    dismissUnknown: (view) => interactions.dismissUnknown(view),
    issue: (view, id, kind, reply) => interactions.issue(view, id, kind, reply),
  });

  composer.hidden = true;
  shell.dataset.operator = "true";

  let api: AtmanClient | undefined;
  let hostSettingsTarget: HostSettingsTarget | undefined;
  let hostSettingsProbe = false;
  const hostSettingsChanges = new EventTarget();
  const pendingInitialPrompts = new Map<string, string>();
  let connectionRevision = 0;
  let revision = 0;
  let listingRead: AbortController | undefined;
  let projectRead: AbortController | undefined;
  let choosingDeletion = false;
  let sidebarOpen = false;
  let desktopSidebarOpen = true;
  const narrowProjects = matchMedia(mediaRailDrawer);
  let requestedSession: string | undefined;
  let requestedLegacy = false;
  let selected: Dtos["SessionView"] | undefined;
  let selectedEdition: SessionEdition | undefined;
  let flowCatalog: SessionCatalog | undefined;
  let connectionRead: AbortController | undefined;
  let activeFlow: FlowClient | undefined;
  let openingSession = false;
  const loadingFlowPages = new WeakSet<SessionEdition>();
  const views = new Map<string, ConversationMemory>();
  const reading = new ConversationReading(tabStorage());
  let conversationRead: AbortController | undefined;
  let conversationSupported = false;
  let overviewSupported = false;
  let defaultFlowSupported = false;
  const defaultFlowRequests = new Map<string, AtmanClient>();
  let overviewSession: string | undefined;
  let overviewEdition: SessionEdition | undefined;
  let overviewCurrentFlow: string | undefined;
  let renderedOverviewFlow: string | undefined;
  let overviewDirectoryRead: AbortController | undefined;
  let overviewDirectoryGeneration = 0;
  let activitySupported = false;
  let terminalsSupported = false;
  let terminalStopSupported = false;
  let timersSupported = false;
  let cancelTimerSupported = false;
  let approvalsSupported = false;
  let draftsSupported = false;
  let artifactsSupported = false;
  let imagesSupported = false;
  let messagePagesSupported = false;
  let recordedText = false;
  let historicalRecordedText = false;
  let workDiffsSupported = false;
  let toolInputSupported = false;
  let mediaSupported = false;
  let previewBlockSupported = false;
  let previewInteractSupported = false;
  let projectPreviewsSupported = false;
  let workLogsSupported = false;
  let workUsageSupported = false;
  let knowledgeSupported = false;
  let knowledgeEdit = false;
  let knowledgeOrganize = false;
  let mcpSupported = false;
  let mcpBrowser = false;
  let mcpConfig = false;
  let mediaSettings = false;
  let providers = false;
  let providerTest = false;
  let providerAccount = false;
  let providerLogin = false;
  let definitions = false;
  let modelTest = false;
  let storageSupported = false;
  let flowWorkspaceSupported = false;
  let worktreesSupported = false;
  let changeWorktreeSupported = false;
  let inboxHistorySupported = false;
  let linksSupported = false;
  let managementSupported = false;
  let namesSupported = false;
  let watchersSupported = false;
  let cancelWatcherSupported = false;
  let saveWatcherSupported = false;
  let suggestSupported = false;
  let imagePaths = false;
  let nudges = false;
  let courseCorrections = false;
  let redirects = false;
  let filePaths = false;
  let commandCompletions = false;
  let coAuthorSupported = false;
  let promptSuggestionsSupported = false;
  let promptSuggestionSettingSupported = false;
  let searchHistorySupported = false;
  let goalPanelSupported = false;
  const pendingGoals = new Map<string, Dtos["FlowGoalEdit"]>();
  const goalReceipts = {
    get(key: string) {
      const local = pendingGoals.get(key);
      if (local || !draftScope) return local;
      try {
        const raw = sessionStorage.getItem("atman.goal." + draftScope + "." + key);
        if (!raw || raw.length > 512 * 1024) return;
        const request = decodeDto("FlowGoalEdit", JSON.parse(raw));
        if (request.flow.session_id + "/" + request.flow.instance_id !== key) return;
        canonicalUuid(request.request_id);
        pendingGoals.set(key, request);
        return request;
      } catch { return; }
    },
    set(key: string, request: Dtos["FlowGoalEdit"]) {
      pendingGoals.set(key, request);
      try { if (draftScope) sessionStorage.setItem("atman.goal." + draftScope + "." + key, JSON.stringify(request)); } catch { /* Retain the exact edit in this tab. */ }
    },
    delete(key: string) {
      pendingGoals.delete(key);
      try { if (draftScope) sessionStorage.removeItem("atman.goal." + draftScope + "." + key); } catch { /* A later read can reconcile the committed receipt. */ }
    },
  };
  let workWorkflowSupported = false;
  let projectPreviewSupported = false;
  let previewFocus: AbortController | undefined;
  let historySupported = false;
  let forkSupported = false;
  let questionsSupported = false;
  let questionControls = { stop: false, refresh: false, keep: false, models: false, live: false, images: false, promptSuggestions: false };
  const questionWindows = new Map<string, QuestionWindow>();
  const questionDrafts = new QuestionDrafts(tabStorage());
  let inbox: InboxControls | undefined;
  const activityTargets = new Map<AbortController, {
    flow: FlowClient; label: string; view?: Dtos["SessionView"]; pane: HTMLElement; draft: ConversationDraftView;
  }>();

  function syncWorkDetails(): void {
    const read = activeWindow === undefined ? conversationRead : windowReads.get(activeWindow);
    const target = !openingSession && read ? activityTargets.get(read)?.draft : undefined;
    presentUsage(workUsageSupported ? target?.latestUsage() : undefined);
    presentLogs(workLogsSupported ? target?.logs() : undefined);
  }

  function syncActivity(): void {
    const read = activeWindow === undefined ? conversationRead : windowReads.get(activeWindow);
    const target = !openingSession && read !== undefined ? activityTargets.get(read) : undefined;
    const question = activeWindow !== undefined && questionWindows.has(activeWindow);
    if (projectPreviewSupported && !openingSession) {
      const verified = target && target.view && (activeWindow === undefined || panelSessions.has(activeWindow)) ? read : undefined;
      if (verified !== previewFocus) {
        previewFocus = verified;
        if (verified && target) projectPreviews.focus(target.flow);
        else projectPreviews.unfocus();
      }
    }
    for (const control of sessionEditCommands) {
      control.disabled = !sessionEditSupported || !editorTarget() ||
        (control.dataset.command === "name-session" && (!autoNameSupported || question || !target?.view));
    }
    const pending = api !== undefined && (openingSession || (read !== undefined && target === undefined && !question));
    tabs.inert = pending;
    if (!pending) {
      overview.select(overviewSupported ? target : undefined);
      syncOverviewDirectory((activeWindow === undefined ? selected : target?.view),
        target?.flow.address.instance_id);
    }
    syncOrigin(!question ? target?.view?.session_id : undefined);
    presentTerminals(terminalsSupported && !question ? target?.flow : undefined, terminalStopSupported);
    activity.select(activitySupported ? target : undefined);
    approvals.select(approvalsSupported ? target : undefined);
    interactions.select(target, target?.draft.head());
    presentHostSettings?.(hostSettingsTarget, Boolean(target && conversationSupported && !question));
    syncWorkDetails();
  }
  const windowReads = new Map<string, AbortController>();
  const settingsFocus = new EventTarget();
  let activeWindow: string | undefined;
  let panelRequest: { session: string; selection: number; error: string | undefined } | undefined;
  let panelSelection = 0;
  const windows = flowWindows(content.parentElement!, content, status, composer, (key) => {
    panelSelection++;
    activeWindow = key;
    input.activate(key === undefined ? conversationRead : windowReads.get(key));
    settingsFocus.dispatchEvent(new Event("change"));
    history.focusChanged();
    fork.focusChanged();
    syncActivity();
  }, key => void promoteWindow(key));
  async function showConversationTarget(pane: HTMLElement): Promise<void> {
    await revealConversation(pane);
    input.resumeFrom(pane);
  }
  const drafts = new ConversationDrafts();
  let draftScope: string | undefined;
  let preferenceScope: string | undefined;
  const preferenceArchive = new PreferenceReceipts(tabStorage());
  let originalCredential: string | undefined;
  const lifetime = new AbortController();
  const historyUI = historyDialog(tabStorage(), lifetime.signal);
  const history = historyUI.controller;
  const fork = mount(SessionFork, { target: document.body, props: {
    storage: tabStorage(),
    hasPending: (pending) => { forkStatusButton.hidden = !pending; },
    install: async (ready, _request, signal) => {
      const source = api;
      if (!source) return false;
      const session = revision;
      const panel = panelSelection;
      const current = () => source === api && session === revision && panel === panelSelection && !openingSession && !signal.aborted;
      const installed = await installPublishedConversation(source, ready.destination, ready.activation, signal, current);
      if (installed) refreshDirectory();
      return installed;
    },
    focusConversation: () => content.focus({ preventScroll: true }),
    knownProjects: () => groupProjects().map((project) => project.root).filter(Boolean),
    openDirectoryPath: async (projectRoot: string, signal: AbortSignal) => {
      const source = api;
      if (!source || signal.aborted) return;
      const selection = revision;
      const sessionId = crypto.randomUUID();
      const folderName = projectRoot.split(/[/\\]/).filter(Boolean).at(-1) || "Untitled Session";
      await source.createSession({ session_id: sessionId, title: folderName, project_root: projectRoot }, { signal });
      if (api !== source || signal.aborted) return;
      refreshDirectory();
      if (selection === revision) {
        setSidebar(false);
        await selectSession(sessionId, true);
      }
    },
  } });
  forkStatusButton.addEventListener("click", () => fork.show(forkStatusButton), { signal: lifetime.signal });
  type SessionRow = Dtos["ListSessionsResponse"][number] & {cleanupPending?: boolean; updated_at?: string | null; tail?: string; goal?: string | null};
  type OpenSession = Pick<Dtos["SessionView"], "session_id" | "project_root" | "title">;
  const mainSessions = new Map<string, OpenSession>();
  const panelSessions = new Map<string, OpenSession>();
  const mainPreviewFlows = new Map<string, FlowClient>();
  const previewRows = new Map<string, HTMLButtonElement>();
  const previewRowId = new WeakMap<Element, string>();
  const visiblePreviews = new Set<string>();
  const previewChanges = new Set<string>();
  let previewFrame: number | undefined;
  const projectPreviews = new ProjectPreviews((id) => {
    previewChanges.add(id);
    if (previewFrame !== undefined) return;
    previewFrame = requestAnimationFrame(() => {
      previewFrame = undefined;
      for (const session of previewChanges) {
        const row = previewRows.get(session);
        if (row?.isConnected) paintProjectPreview(row, session);
      }
      previewChanges.clear();
    });
  }, () => (narrowProjects.matches ? sidebarOpen : desktopSidebarOpen) ? visiblePreviews : new Set());
  const previewVisibility = new IntersectionObserver((observations) => {
    for (const { target, isIntersecting } of observations) {
      const id = previewRowId.get(target);
      if (id === undefined || previewRows.get(id) !== target) continue;
      if (isIntersecting) visiblePreviews.add(id);
      else visiblePreviews.delete(id);
    }
    projectPreviews.wake();
  }, { root: sessions });

  function clearPreviewRows(): void {
    previewVisibility.disconnect();
    previewRows.clear();
    visiblePreviews.clear();
  }

  function retireProjectPreviews(): void {
    projectPreviewSupported = false;
    previewFocus = undefined;
    projectPreviews.close();
    mainPreviewFlows.clear();
    clearPreviewRows();
    previewChanges.clear();
    if (previewFrame !== undefined) cancelAnimationFrame(previewFrame);
    previewFrame = undefined;
  }

  function retainProjectPreview(flow: FlowClient): void {
    if (!projectPreviews.target(flow.address.session_id)) projectPreviews.keep(flow);
  }

  function detachProjectPanel(flow: FlowClient): void {
    const id = flow.address.session_id;
    if (projectPreviews.target(id)?.address.instance_id !== flow.address.instance_id) return;
    const panel = [...panelSessions].reverse().find(([, owner]) => owner.session_id === id);
    const read = panel && windowReads.get(panel[0]);
    const sibling = mainPreviewFlows.get(id) ?? (read && activityTargets.get(read)?.flow);
    if (sibling) projectPreviews.keep(sibling);
    else projectPreviews.remove(id);
  }

  function openedSessions(): Map<string, OpenSession> {
    const opened = new Map<string, OpenSession>();
    for (const view of panelSessions.values()) opened.set(view.session_id, view);
    for (const view of mainSessions.values()) opened.set(view.session_id, view);
    return opened;
  }

  type ProjectPage = Dtos["ProjectListPage"];
  type ProjectGroup = { root: string; label: string; pinned: boolean; record?: Dtos["ProjectListEntry"]; count?: number; sessions: SessionRow[] };
  let sessionRows: readonly SessionRow[] | undefined;
  let projectPage: ProjectPage | undefined;
  let projectsSupported = false;
  let directorySupported = false;
  let sessionEditSupported = false;
  let autoNameSupported = false;
  let projectPinSupported = false;
  let projectEditSupported = false;
  let pinWrite: { fingerprint: string } | undefined;
  let pinError: { fingerprint: string; message: string } | undefined;
  let lastUnpinned: { record: Dtos["ProjectListEntry"]; host: string } | undefined;
  let projectError: string | undefined;
  let catalogError: string | undefined;
  const sidebarProjects = new Map<string, boolean>();
  const workspaceProjects = new Map<string, boolean>();
  const hubProjects = new Map<string, boolean>();
  let hubSessions: { directory: HTMLElement; field: HTMLInputElement } | undefined;
  let landingUnmount: (() => void) | undefined;
  let landingConsole: { update: (next: LandingConsoleState) => void } | undefined;
  let landingStack: HTMLElement | undefined;
  let landingHubHost: HTMLElement | undefined;

  function clearLanding(): void {
    landingUnmount?.();
    landingUnmount = undefined;
    landingHubHost = undefined;
    if (landingConsole) {
      void unmount(landingConsole);
      landingConsole = undefined;
    }
    landingStack?.remove();
    landingStack = undefined;
  }
  const directoryLinkOwner = {};
  const transientDirectoryError = (error: unknown): boolean =>
    error instanceof ClientError &&
    (error.kind === "transport" ||
      error.kind === "timeout" ||
      (error.kind === "http" && (error.status ?? 0) >= 500));
  const projectDirectory = new ProjectDirectory(() => {
    if (projectDirectory.loadingQuery) sidebar.setAttribute("aria-busy", "true");
    else sidebar.removeAttribute("aria-busy");
    if (directorySupported) {
      if (projectDirectory.groups.error) link.mark(directoryLinkOwner, "reconnecting");
      else if (projectDirectory.groups.value) link.mark(directoryLinkOwner, false);
    }
    renderSessions();
    renderWorkspaceLanding();
  });
  const workspacePicker = mount(WorkspacePicker, { target: document.body, props: {
    storage: tabStorage(),
    captureNavigation: () => {
      const source = api;
      const session = revision;
      const panel = panelSelection;
      return () => source === api && session === revision && panel === panelSelection && !openingSession;
    },
    install: installWorkspace,
    pinObserved: refreshDirectory,
    hasPending: (pending) => {
      const label = pending ? "Resume opening workspace" : "New Project";
      newProjectButton.setAttribute("aria-label", label);
      newProjectButton.title = label;
      newProjectButton.classList.toggle("workspace-pending", pending);
    },
    focusConversation: () => content.focus({ preventScroll: true }),
    knownProjects: () => groupProjects().map((project) => project.root).filter(Boolean),
    openDirectoryPath: async (projectRoot: string, signal: AbortSignal) => {
      const source = api;
      if (!source || signal.aborted) return;
      const selection = revision;
      const sessionId = crypto.randomUUID();
      const folderName = projectRoot.split(/[/\\]/).filter(Boolean).at(-1) || "Untitled Session";
      await source.createSession({ session_id: sessionId, title: folderName, project_root: projectRoot }, { signal });
      if (api !== source || signal.aborted) return;
      refreshDirectory();
      if (selection === revision) {
        setSidebar(false);
        await selectSession(sessionId, true);
      }
    },
  } });

  const browserKeys = {
    token: "atman.web.token",
    host: "atman.web.host",
    session: "atman.web.session",
    flows: "atman.web.flows",
    draftScope: "atman.web.draft-scope",
  };
  let activeHost = "local";

  function storageKey(key: keyof typeof browserKeys): string {
    if (key === "token" || key === "host" || activeHost === "local") return browserKeys[key];
    return `${browserKeys[key]}.${activeHost}`;
  }

  function saved(key: keyof typeof browserKeys): string | undefined {
    try {
      return sessionStorage.getItem(storageKey(key)) ?? undefined;
    } catch {
      return undefined;
    }
  }

  function remember(key: keyof typeof browserKeys, value?: string): void {
    try {
      if (value === undefined) sessionStorage.removeItem(storageKey(key));
      else sessionStorage.setItem(storageKey(key), value);
    } catch {
      // Browsing with storage disabled still supports a live connection.
    }
  }
  activeHost = saved("host") || "local";
  function syncHostBadge(): void {
    if (hostButton) {
      hostButton.textContent = `@${activeHost} ▾`;
      hostButton.title = activeHost === "local" ? `Host: local (${location.host})` : `Remote Host: ${activeHost}`;
    }
    document.title = activeHost === "local" ? `atman · ${location.host}` : `atman · @${activeHost}`;
  }
  syncHostBadge();

  function rememberedFlows(): Record<string, string> {
    const raw = saved("flows");
    if (!raw || raw.length > 4096) return {};
    try {
      const entries: unknown = JSON.parse(raw);
      if (entries === null || typeof entries !== "object" || Array.isArray(entries)) return {};
      return Object.fromEntries(Object.entries(entries).slice(-32).map(([session, flow]) =>
        [canonicalUuid(session), canonicalUuid(flow as string)]));
    } catch {
      return {};
    }
  }

  function rememberFlow(flow: FlowClient): void {
    const { session_id, instance_id } = flow.address;
    const known = rememberedFlows();
    delete known[session_id];
    const entries = [...Object.entries(known), [session_id, instance_id]].slice(-32);
    remember("flows", JSON.stringify(Object.fromEntries(entries)));
  }

  function setOpening(opening: boolean, sync = true): void {
    const wasOpening = openingSession;
    openingSession = opening;
    if (wasOpening !== opening) settingsFocus.dispatchEvent(new Event("change"));
    history.focusChanged();
    fork.focusChanged();
    if (sync) syncActivity();
    composer.inert = opening;
    status.classList.toggle("in-place", opening && activeFlow !== undefined);
  }

  function setSidebar(open: boolean): void {
    if (!open && narrowProjects.matches && choosingDeletion) chooseDeletion(false);
    if (sidebarOpen !== open) panelSelection++;
    sidebarOpen = open;
    shell.classList.toggle("sidebar-open", open);
    updateSidebarToggle();
    if (projectPreviewSupported) projectPreviews.wake();
  }

  function updateSidebarToggle(): void {
    sidebarToggle.setAttribute("aria-expanded", String(narrowProjects.matches ? sidebarOpen : desktopSidebarOpen));
  }

  function setDesktopSidebar(open: boolean): void {
    if (!open && !narrowProjects.matches && choosingDeletion) chooseDeletion(false);
    if (desktopSidebarOpen !== open) panelSelection++;
    desktopSidebarOpen = open;
    shell.classList.toggle("projects-collapsed", !open);
    updateSidebarToggle();
    if (projectPreviewSupported) projectPreviews.wake();
  }

  const newSessionCommand = button("New Session", "New Session", () => openCreateSession(), "command-action");
  newSessionCommand.disabled = true;
  newSessionCommand.dataset.command = "new-session";
  const sessionSearch = button("Switch Session", "Switch Session", focusProjectSearch, "command-action");
  sessionSearch.dataset.command = "sessions";
  const projectSearch = button("Find Project", "Find Project", focusProjectSearch, "command-action");
  projectSearch.dataset.command = "projects";
  let originSupported = false;
  let originSelection: {api:AtmanClient; session:string; read:AbortController; original?:string} | undefined;
  const deleteOriginalCommand = button("Delete original history", "Delete original history", () => {
    if (!originSelection?.original || !connectionRead || originSelection.api !== api) return;
    const {api:source, session, original} = originSelection;
    sessionEditor.show({id:original, api:source, signal:connectionRead.signal, original:true, continuation:session, autoName:false, instance:undefined},
      "Original Session history", "delete", []);
  }, "command-action");
  deleteOriginalCommand.dataset.command = "delete-old-session";
  deleteOriginalCommand.disabled = true;
  function syncOrigin(session?:string, refresh=false) {
    if (!refresh && originSelection?.session === session && originSelection?.api === api) return;
    originSelection?.read.abort();
    originSelection = undefined;
    deleteOriginalCommand.disabled = true;
    if (!session || !originSupported || !api || !connectionRead) return;
    const request = {api, session, read:new AbortController()};
    originSelection = request;
    const signal = AbortSignal.any([connectionRead.signal, request.read.signal]);
    void api.continuationOrigin(session, false, {signal}).then(result => {
      if (originSelection !== request || signal.aborted || !result.original) return;
      originSelection.original = result.original;
      deleteOriginalCommand.disabled = false;
    }).catch(() => { /* Navigation or an explicit directory refresh retries this optional command. */ });
  }
  const deleteSessionCommand = button("Delete a Session", "Delete a Session", () => {
    chooseDeletion(true);
    focusSidebarSearch();
  }, "command-action");
  deleteSessionCommand.dataset.command = "delete-session";
  deleteSessionCommand.disabled = true;
  const deleteGuide = element("div", "directory-selection");
  deleteGuide.hidden = true;
  deleteGuide.append(element("span", "", "Choose a closed Session to delete"),
    button("Cancel", "Cancel Session selection", focusProjectSearch));
  sessions.before(deleteGuide);
  // The description of the control under the pointer or focus, in the rail footer like the terminal sidebar's hint line.
  const railHint = element("p", "rail-hint");
  railHint.setAttribute("aria-hidden", "true");
  sessions.after(railHint);
  const hintFor = (event: Event) => {
    const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-hint]") : null;
    railHint.textContent = (event.type === "pointerover" || event.type === "focusin") && target && sidebar.contains(target)
      ? target.dataset.hint ?? "" : "";
  };
  for (const type of ["pointerover", "pointerout", "focusin", "focusout"]) sidebar.addEventListener(type, hintFor, { signal: lifetime.signal });
  function chooseDeletion(enabled: boolean) {
    if (choosingDeletion === enabled) return;
    choosingDeletion = enabled;
    deleteGuide.hidden = !enabled;
    renderSessions();
  }
  function editorTarget(): OpenSession | undefined {
    return openingSession ? undefined : activeWindow === undefined ? selected : panelSessions.get(activeWindow);
  }
  const sessionEditCommands = (["rename", "move", "name"] as const).map(mode => {
    const control = button(mode, mode, () => {
      const view = editorTarget();
      if (!view) return;
      const read = activeWindow === undefined ? conversationRead : windowReads.get(activeWindow);
      const flow = read && activityTargets.get(read)?.flow;
      if (mode === "name" && (!flow || flow.address.session_id !== view.session_id)) return;
      openEditor(view.session_id, view.title || view.session_id.slice(0, 8), mode, flow?.address.instance_id);
    }, "command-action");
    control.dataset.command = mode + "-session";
    control.disabled = true;
    return control;
  });
  shell.append(newSessionCommand, sessionSearch, projectSearch, deleteSessionCommand, deleteOriginalCommand, ...sessionEditCommands);
  function focusProjectSearch(): void {
    chooseDeletion(false);
    focusSidebarSearch();
  }
  function focusSidebarSearch(): void {
    if (narrowProjects.matches) setSidebar(true);
    else setDesktopSidebar(true);
    requestAnimationFrame(() => {
      if (!lifetime.signal.aborted) search.focus({ preventScroll: true });
    });
  }

  function updateSearch(): void {
    if (hubSessions && hubSessions.field.value !== search.value) hubSessions.field.value = search.value;
    if (directorySupported) {
      sessions.scrollTop = 0;
      if (hubSessions) hubSessions.directory.scrollTop = 0;
      projectDirectory.search(search.value);
      return;
    }
    renderSessions();
    renderWorkspaceLanding();
  }

  search.maxLength = 256;
  search.addEventListener("input", updateSearch, { signal: lifetime.signal });
  sidebar.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && choosingDeletion && !event.isComposing) {
      event.preventDefault(); event.stopPropagation(); focusProjectSearch(); return;
    }
    navigateSessionDirectory(event, sessions, search);
  }, { signal: lifetime.signal });

  function navigateSessionDirectory(event: KeyboardEvent, directory: HTMLElement, field: HTMLInputElement): void {
    if (event.defaultPrevented) return;
    const origin = event.target;
    if (origin !== field && !(origin instanceof HTMLElement && origin.classList.contains("session-row"))) return;
    if (!["ArrowDown", "ArrowUp", "Enter"].includes(event.key) || event.isComposing) return;
    if (event.key === "Enter" && origin !== field) return;
    if (directorySupported && projectDirectory.loadingQuery) return;
    const choices = [...directory.querySelectorAll<HTMLButtonElement>(".session-row:not(:disabled)")]
      .filter((row) => row.getClientRects().length > 0);
    if (!choices.length) return;
    const index = choices.findIndex((row) => row === origin);
    if (event.key === "Enter") choices[0]?.click();
    else if (index === 0 && event.key === "ArrowUp") field.focus();
    else choices[index < 0 ? (event.key === "ArrowUp" ? choices.length - 1 : 0) : index + (event.key === "ArrowUp" ? -1 : 1)]?.focus();
    event.preventDefault();
  }

  function mountHubSessions(directory: HTMLElement, field: HTMLInputElement): () => void {
    const listeners = new AbortController();
    const mounted = { directory, field };
    hubSessions = mounted;
    field.value = search.value;
    field.addEventListener("input", () => { search.value = field.value; updateSearch(); }, { signal: listeners.signal });
    field.addEventListener("keydown", event => navigateSessionDirectory(event, directory, field), { signal: listeners.signal });
    directory.addEventListener("keydown", event => navigateSessionDirectory(event, directory, field), { signal: listeners.signal });
    const unmount = projectHub.mount(directory);
    renderHubSessions(groupProjects(openedSessions()));
    return () => {
      listeners.abort();
      unmount();
      if (hubSessions === mounted) hubSessions = undefined;
    };
  }

  /** The Projects hub (project-hub.ts) reads the same directory as the rail and writes through the same receipts. */
  const hubEnv = {
    sessionNode: (row: SessionRow) => sessionRow(row, false, false),
    currentRoot: () => selected?.project_root ?? undefined,
    canPin: () => projectPinSupported,
    canEdit: () => directorySupported && projectEditSupported,
    mutate: (record: Dtos["ProjectListEntry"], change: HubChange) => mutateProject(record, change),
    refresh: () => refreshDirectory(),
    loading: () => projectDirectory.loadingQuery || projectDirectory.groups.read !== undefined || projectRead !== undefined,
    error: () => projectDirectory.groups.error ?? projectError ?? catalogError,
    directoryControls: () => directoryControls(),
    sessions: {
      sort: (root: string) => directorySupported ? projectDirectory.sort(root) : "newest_first",
      setSort: (root: string, sort: Dtos["ProjectSessionSort"]) => { if (directorySupported) projectDirectory.setSort(root, sort); },
      ensure: (root: string) => { if (directorySupported && !projectDirectory.sessions(root)) void projectDirectory.loadSessions(root); },
      loading: (root: string) => projectDirectory.sessions(root)?.read !== undefined,
      error: (root: string) => projectDirectory.sessions(root)?.error,
      more: (root: string) => directorySupported && projectDirectory.sessions(root)?.value?.page.after != null,
      loadMore: (root: string) => { if (directorySupported) void projectDirectory.loadSessions(root, projectDirectory.sessions(root)?.value?.page.after != null); },
    },
  };
  const projectHub = createProjectHub<SessionRow>(hubEnv);
  const landingHub = createProjectHub<SessionRow>({ ...hubEnv,
    extra: () => [button("New Session", "New Session", () => openCreateSession(), "primary")] });

  async function mutateProject(record: Dtos["ProjectListEntry"], change: HubChange): Promise<string | undefined> {
    if (change.kind === "pin") {
      await setProjectPinned(record, change.pinned);
      return pinError?.fingerprint === record.fingerprint ? pinError.message : undefined;
    }
    const source = api;
    const observed = projectDirectory.catalogFor(record);
    if (!source || !projectEditSupported || !observed || pinWrite) return "The Project directory changed. Refresh and try again.";
    const write = { fingerprint: record.fingerprint };
    pinWrite = write;
    try {
      await source.editProject({ fingerprint: record.fingerprint, expected_revision: observed,
        change: change.kind === "delete" ? { kind: "delete" } : { kind: "set_archived", archived: change.archived } });
      if (api !== source) return undefined;
      await projectDirectory.refresh();
      return undefined;
    } catch (error) {
      return message(error);
    } finally {
      if (pinWrite === write) pinWrite = undefined;
      if (api === source) { renderSessions(); renderWorkspaceLanding(); }
    }
  }

  function setStatus(text: string, loading = false, failed = false): void {
    status.classList.toggle("error", failed);
    status.replaceChildren(
      ...(loading ? [element("span", "loading-mark")] : []),
      document.createTextNode(text),
    );
  }

  function empty(title: string, copy: string, ...buttons: HTMLButtonElement[]): HTMLElement {
    clearLanding();
    const block = element("section", "empty");
    block.append(element("h2", "", title));
    if (copy) block.append(element("p", "muted", copy));
    if (buttons.length > 0) {
      const actions = element("div", "empty-actions");
      actions.append(...buttons);
      block.append(actions);
    }
    content.replaceChildren(block);
    return block;
  }

  function closeConversation(sync = true): void {
    clearLanding();
    conversationRead?.abort();
    conversationRead = undefined;
    activeFlow = undefined;
    if (activeWindow === undefined) input.activate();
    if (sync) syncActivity();
  }

  function isCurrentSession(row: SessionRow): boolean {
    return (
      row.persistent == null ? requestedLegacy && row.id === requestedSession : row.id === selected?.session_id
    );
  }

  function paintProjectPreview(row: HTMLButtonElement, id: string): void {
    const preview = row.querySelector<HTMLElement>(".session-preview");
    const { text, activity, unread } = projectPreviews.view(id);
    // A Session that is not open has no live preview: keep the recorded tail the directory sent.
    const shown = text || (row.classList.contains("session-open") ? "" : preview?.textContent ?? "");
    if (preview && preview.textContent !== shown) preview.textContent = shown;
    row.dataset.activity = activity;
    row.dataset.unread = unread ?? "";
    const bar = sessionBar({ activity, unread, current: row.getAttribute("aria-current") === "true", open: row.classList.contains("session-open") });
    const marker = row.querySelector<HTMLElement>(".session-marker");
    if (marker) marker.dataset.bar = bar;
    const hint = barHint(bar);
    row.title = [row.getAttribute("aria-label"), hint].filter(Boolean).join(" · ");
    const description = [hint?.replace(/ · Enter to .*$/, ""), shown].filter(Boolean).join(" · ");
    if (description) row.setAttribute("aria-description", description);
    else row.removeAttribute("aria-description");
  }

  function sessionRow(row: SessionRow, allowPanel: boolean, opened: boolean): HTMLElement {
    const label = row.title || row.id.slice(0, 8);
    const legacy = row.persistent == null;
    const pickForDeletion = allowPanel && choosingDeletion;
    const editable = (legacy ? originalEditSupported : sessionEditSupported) && row.status !== "unavailable";
    const openAction = (mode: "rename" | "delete") => {
      if (legacy) {
        if (originalEditSupported && api && connectionRead) sessionEditor.show({
          id:row.id, api, signal:connectionRead.signal, original:true, autoName:false, instance:undefined,
        }, label, row.cleanupPending ? "delete" : mode, []);
      } else openEditor(row.id, label, mode);
    };
    const node = button("", label, () => {
      if (pickForDeletion) {
        if (!choosingDeletion || !editable || (!legacy && !canDeleteSession(row.id))) return;
        chooseDeletion(false);
        search.focus({preventScroll:true});
        openAction("delete");
        return;
      }
      if (row.cleanupPending) { openAction("delete"); return; }
      setSidebar(false);
      sidebarProjects.set(row.project_root ?? "", true);
      if (row.persistent == null) {
        showLegacySession(row.id, label);
      } else {
        void selectSession(row.id);
      }
      showConversationTarget(content);
    }, "session-row");
    node.setAttribute("aria-current", String(isCurrentSession(row)));
    node.dataset.hint = "Open conversation";
    node.dataset.session = `${row.id}/${row.persistent == null ? "legacy" : "native"}`;
    const copy = element("span", "session-title", label);
    if (row.persistent == null) {
      copy.append(element("span", "session-meta", row.cleanupPending ? "Cleanup pending" : "Legacy"));
    } else if (allowPanel && opened && projectPreviewSupported) {
      copy.append(element("span", "session-preview"));
      previewRows.set(row.id, node);
      previewRowId.set(node, row.id);
      previewVisibility.observe(node);
    } else if (row.tail) {
      // The end of the latest output of a closed Session, as the directory recorded it.
      copy.append(element("span", "session-preview", redact(row.tail)));
    } else if (row.status !== "idle") {
      copy.append(element("span", "session-meta", row.status));
    }
    const marker = element("span", "session-marker");
    marker.setAttribute("aria-hidden", "true");
    const age = ageLabel(row.updated_at, Date.now());
    node.append(marker, copy);
    if (age) node.append(element("span", "session-age", age));
    node.classList.toggle("session-open", opened);
    paintProjectPreview(node, row.id);
    if (pickForDeletion) {
      node.disabled = !editable || (!legacy && !canDeleteSession(row.id, opened));
      node.setAttribute("aria-haspopup","dialog");
      return node;
    }
    const canOpenPanel = !legacy && allowPanel && conversationSupported &&
      !(activeFlow?.address.session_id === row.id && selected?.default_flow === activeFlow.address.instance_id);
    if (!opened && !canOpenPanel && !editable) return node;
    const item = element("div", "project-session-actions");
    const actions = element("div", "session-actions");
    const pending = panelRequest?.session === row.id && panelRequest.selection === panelSelection ? panelRequest : undefined;
    if (editable) {
      const edit = button("⋯", `Manage ${label}`, () => openAction("rename"), "session-panel-launch");
      edit.dataset.session = node.dataset.session;
      edit.dataset.action = "manage";
      edit.dataset.hint = "Rename, move or delete this session";
      edit.setAttribute("aria-haspopup", "dialog");
      actions.append(edit);
      node.addEventListener("contextmenu", event => { event.preventDefault(); openAction("rename"); });
      node.addEventListener("keydown", event => {
        if (event.key !== "F2" && event.key !== "Delete") return;
        event.preventDefault();
        openAction(event.key === "F2" ? "rename" : "delete");
      });
    }
    if (canOpenPanel) {
      const panel = button("↗", `Open ${label} in panel`, () => void openSessionPanel(row.id, label), "session-panel-launch");
      panel.dataset.session = node.dataset.session;
      panel.dataset.action = "open-panel";
      panel.dataset.hint = "Open as panel";
      if (pending && pending.error === undefined) panel.setAttribute("aria-busy", "true");
      actions.append(panel);
    }
    if (opened) {
      const close = button("×", `Close ${label} (execution continues)`, () => closeSession(row.id), "session-panel-launch");
      close.dataset.session = node.dataset.session;
      close.dataset.action = "close-session";
      close.dataset.hint = "Close session · execution continues";
      actions.append(close);
    }
    item.append(node, actions);
    if (pending?.error !== undefined) {
      const error = element("p", "session-panel-feedback error", pending.error);
      error.setAttribute("role", "status");
      item.append(error);
    }
    return item;
  }

  function groupProjects(opened?: ReadonlyMap<string, OpenSession>): ProjectGroup[] {
    const query = search.value.trim().toLowerCase();
    const groups = new Map<string, ProjectGroup>();
    for (const group of projectDirectory.groups.value?.rows ?? []) {
      const root = group.project_root ?? "";
      const page = projectDirectory.sessions(root)?.value;
      // A page of one project's Sessions has no tails of its own: the listing in the group has them.
      const tails = new Map(group.preview.flatMap((row) => row.preview ? [[row.id, row.preview] as const] : []));
      const goals = new Map(group.preview.flatMap((row) => row.goal ? [[row.id, row.goal] as const] : []));
      groups.set(root, {
        root,
        label: group.label,
        pinned: group.record?.pinned ?? false,
        ...(group.record == null ? {} : { record: group.record }),
        count: page?.page.total ?? group.session_count,
        sessions: (page?.rows ?? group.preview).map((row): SessionRow => {
          const tail = tails.get(row.id) ?? row.preview;
          const goal = row.goal ?? goals.get(row.id);
          return {
            id: row.id, title: row.title, project_root: root || null,
            cleanupPending: !!row.cleanup_pending, status: row.available ? "idle" : "unavailable", ...(row.kind === "native" ? { persistent: {} } : {}),
            ...(row.updated_at ? { updated_at: row.updated_at } : {}),
            ...(tail ? { tail } : {}),
            ...(goal ? { goal } : {}),
          };
        }),
      });
    }
    for (const project of projectPage?.projects ?? []) {
      groups.set(project.project_root, {
        root: project.project_root,
        label: project.display_name,
        pinned: project.pinned,
        record: project,
        sessions: [],
      });
    }
    // A freshly opened Session may arrive before its directory row.
    const missing = new Map(opened);
    const rows = [...(sessionRows ?? [])];
    for (const row of rows) if (row.persistent != null) missing.delete(row.id);
    for (const group of groups.values()) for (const row of group.sessions) if (row.persistent != null) missing.delete(row.id);
    for (const view of missing.values()) {
      if (directorySupported && query && ![view.title ?? "", view.project_root ?? "", view.session_id,
        groups.get(view.project_root ?? "")?.label ?? ""].some((value) => value.toLowerCase().includes(query))) continue;
      rows.push({ id: view.session_id, persistent: {}, status: "idle", project_root: view.project_root ?? null,
        ...(view.title == null ? {} : { title: view.title }) });
    }
    for (const row of rows) {
      const root = row.project_root ?? "";
      let project = groups.get(root);
      if (project === undefined) {
        const label =
          root.split(/[/\\]/).filter(Boolean).at(-1) ?? (root || "No project");
        project = { root, label, pinned: false, sessions: [] };
        groups.set(root, project);
      }
      project.sessions.push(row);
    }
    const hasOpen = (project: ProjectGroup) => project.sessions.some((row) => row.persistent != null && opened?.has(row.id));
    const openRoots = new Set([...groups.values()].filter(hasOpen).map((project) => project.root));
    const visible: ProjectGroup[] = [];
    for (const project of groups.values()) {
      if (directorySupported || !query || [project.label, project.root].some((value) => value.toLowerCase().includes(query))) {
        visible.push(project);
        continue;
      }
      const matching = project.sessions.filter((row) =>
        row.title?.toLowerCase().includes(query) || row.id.toLowerCase().includes(query));
      if (matching.length) visible.push({ ...project, sessions: matching });
    }
    return visible.sort(
      (left, right) =>
        Number(right.pinned) - Number(left.pinned) ||
        Number(openRoots.has(right.root)) - Number(openRoots.has(left.root)) ||
        Number(!left.root) - Number(!right.root) ||
        left.label.localeCompare(right.label) ||
        left.root.localeCompare(right.root),
    );
  }

  function projectTree(
    projects: ProjectGroup[],
    expanded: Map<string, boolean>,
    searching: boolean,
    opened?: ReadonlyMap<string, OpenSession>,
  ): HTMLElement {
    const tree = element("div", "project-tree");
    // A band names the pinned run; with nothing pinned the list stays unlabelled.
    const anyPinned = projects.some((project) => project.pinned);
    let band: boolean | undefined;
    for (const project of projects) {
      if (anyPinned && band !== project.pinned) {
        band = project.pinned;
        const otherLabel = !searching && projectPinSupported ? "Open projects" : "Other projects";
        tree.append(element("div", "rail-band", project.pinned ? "Pinned projects" : otherLabel));
      }
      const group = element("details", "project-group");
      const summary = element("summary", "project-summary");
      const flag = project.record?.path_available === false ? "MISSING"
        : project.record?.archived ? "ARCHIVED" : "";
      summary.title = [project.root || project.label, flag === "MISSING" ? "Missing path" : flag === "ARCHIVED" ? "Archived" : ""]
        .filter(Boolean).join(" · ");
      summary.dataset.project = project.root;
      // Name and grey path on the left, the +/− fold marker on the right with the session count under it, as in
      // the terminal sidebar's project row (project_sidebar.rs: Action::Expand). Nothing else shares this row.
      const marker = element("span", "project-chevron");
      marker.setAttribute("aria-hidden", "true");
      const name = element("span", "project-name", project.label);
      if (flag) name.append(element("span", "project-flag", flag));
      if (project.root) {
        // Cut in the middle to the cells that fit, half and half, as the terminal does (project_sidebar.rs:1710 calling
        // width.rs:82-96 `middle_truncate`), so the cut leaves no gap after the ellipsis.
        const path = element("span", "project-path");
        showCutPath(path, project.root);
        name.append(path);
      }
      const total = project.count ?? project.sessions.length;
      const count = element("span", "project-count", String(total));
      count.title = `${total} ${total === 1 ? "Session" : "Sessions"}`;
      summary.dataset.hint = "Expand or collapse project";
      summary.append(name, marker, count);
      const list = element("div", "project-rows");
      const current = project.sessions.some(isCurrentSession);
      summary.classList.toggle("contains-current", current);
      if (!searching && current && !expanded.has(project.root)) expanded.set(project.root, true);
      group.open = searching || (expanded.get(project.root) ?? (current || projects.length === 1));
      const showRows = () => {
        if (list.hasChildNodes()) return;
        const isOpen = (row: SessionRow) => row.persistent != null && opened?.has(row.id) === true;
        const page = projectDirectory.sessions(project.root);
        const modern = directorySupported && project.count !== undefined;
        if (modern && !page && project.count && projectDirectory.sort(project.root) !== "newest_first") {
          queueMicrotask(() => {
            if (group.isConnected && group.open && !projectDirectory.sessions(project.root)) void projectDirectory.loadSessions(project.root);
          });
        }
        const visible = modern
          ? [...project.sessions.filter(isOpen), ...project.sessions.filter((row) => !isOpen(row))]
          : opened === undefined || searching ? project.sessions : sidebarSessionRows(project.sessions, isOpen);
        // One Session needs no order, as in the terminal.
        if (modern && (project.count ?? 0) > 1) {
          const controls = element("div", "project-session-controls");
          controls.append(sortControl(project, projectDirectory.sort(project.root),
            (sort) => projectDirectory.setSort(project.root, sort), page?.read !== undefined));
          list.append(controls);
        }
        if (visible.length) list.append(...visible.map((row) => sessionRow(row, opened !== undefined, isOpen(row))));
        else if (modern || sessionRows !== undefined) list.append(element("p", "sidebar-message", "No Sessions"));
        if (modern) {
          if (page?.error) list.append(element("p", "sidebar-message error", page.error));
          const more = page?.value ? page.value.page.after != null : (project.count ?? 0) > 5;
          if (more || page?.error) {
            const action = page?.error ? "Retry" : "More Sessions";
            const next = button(action, `${action} in ${project.label}`, () =>
              void projectDirectory.loadSessions(project.root, page?.value?.page.after != null), "project-session-more");
            next.dataset.project = project.root;
            next.dataset.action = "more-sessions";
            next.setAttribute("aria-disabled", String(page?.read !== undefined));
            list.append(next);
          }
        }
      };
      if (group.open) showRows();
      summary.addEventListener("click", () => {
        if (!searching) expanded.set(project.root, !group.open);
        if (!group.open) showRows();
      });
      group.append(summary, list);
      if (project.record && opened !== undefined && !choosingDeletion) {
        // One strip under the sessions: equal cells, one centred symbol each, the description in the rail footer
        // on hover or focus (project_sidebar.rs: Action::New and Action::Pin).
        const record = project.record;
        const actions = element("div", "project-actions");
        actions.setAttribute("role", "group");
        actions.setAttribute("aria-label", `Actions for ${project.label}`);
        const cell = (symbol: string, label: string, hint: string, action: string, run: () => void) => {
          const node = button(symbol, label, run, "rail-action");
          node.dataset.hint = hint;
          node.dataset.project = project.root;
          node.dataset.action = action;
          return node;
        };
        actions.append(cell("+ Session", `New Session in ${project.label}`, "New session in this project", "create",
          () => openCreateSession(project.root, true)));
        if (projectPinSupported) {
          const pin = cell(record.pinned ? "Unpin" : "Pin", `${record.pinned ? "Unpin" : "Pin"} ${project.label}`,
            record.pinned ? "Unpin project" : "Pin project", "pin", () => void setProjectPinned(record, !record.pinned));
          pin.setAttribute("aria-disabled", String(pinWrite !== undefined));
          if (pinWrite?.fingerprint === record.fingerprint) pin.setAttribute("aria-busy", "true");
          actions.append(pin);
        }
        group.append(actions);
        if (pinError?.fingerprint === record.fingerprint) {
          const feedback = element("p", "sidebar-message error", pinError.message);
          feedback.setAttribute("role", "status");
          group.append(feedback);
        }
      }
      tree.append(group);
    }
    return tree;
  }

  function directoryControls(): HTMLElement[] {
    if (directorySupported) {
      const feed = projectDirectory.groups;
      if (feed.error) return [element("p", "sidebar-message error", feed.error),
        button("Retry Projects", "Reload the Project directory", () => void projectDirectory.loadGroups(), "directory-more")];
      if (feed.value?.page.after != null) {
        const more = button("…", "Load more Projects", () => {
          if (!pinWrite) void projectDirectory.loadGroups(true);
        }, "directory-more");
        more.setAttribute("aria-disabled", String(feed.read !== undefined || pinWrite !== undefined));
        return [more];
      }
      if (projectDirectory.loadingQuery && feed.value === undefined) {
        const loading = element("p", "sidebar-message project-loading");
        loading.setAttribute("role", "status");
        loading.append(element("span", "loading-mark"), document.createTextNode("Loading Projects…"));
        return [loading];
      }
      return [];
    }
    if (projectError !== undefined) {
      return [element("p", "sidebar-message error", projectError),
        button("Retry Projects", "Reload the Project directory", () => void loadProjects(), "directory-more")];
    }
    if (projectPage?.after == null) return [];
    const more = button("…", "Load more Projects", () => void loadProjects(true), "directory-more");
    more.disabled = projectRead !== undefined || pinWrite !== undefined;
    return [more];
  }

  function preserveDirectoryPosition(container: HTMLElement, fallback: HTMLElement): () => void {
    const focused = document.activeElement as HTMLElement | null;
    const focus = container.contains(focused) ? focused?.dataset : undefined;
    const onMore = container.contains(focused) && focused?.matches(".directory-more");
    const scroll = container.scrollTop;
    return () => {
      container.scrollTop = scroll;
      const session = focus?.session === undefined ? [] : [...container.querySelectorAll<HTMLElement>("[data-session]")]
        .filter((row) => row.dataset.session === focus.session);
      const project = focus?.project === undefined ? [] : [...container.querySelectorAll<HTMLElement>("[data-project]")]
        .filter((row) => row.dataset.project === focus.project);
      const target = focus?.session !== undefined
        ? session.find((row) => row.dataset.action === focus.action) ?? session.find((row) => row.dataset.action === undefined) ?? fallback
        : focus?.project !== undefined
          ? project.find((row) => row.dataset.action === focus.action) ?? project.find((row) => row.dataset.action === undefined) ?? fallback
          : onMore ? container.querySelector<HTMLElement>(".directory-more") ?? fallback : undefined;
      target?.focus({ preventScroll: true });
    };
  }

  function renderSessions(): void {
    const restore = preserveDirectoryPosition(sessions, search);
    clearPreviewRows();
    sessions.replaceChildren();
    railHint.textContent = "";
    const opened = openedSessions();
    const projects = groupProjects(opened);
    const searching = Boolean(search.value.trim());
    const railProjects = !searching && projectPinSupported
      ? projects.filter((project) =>
          project.pinned || project.sessions.some((row) => row.persistent != null && opened.has(row.id)))
      : projects;
    renderSessionDirectory(sessions, railProjects, sidebarProjects, searching, opened, projects.length);
    restore();
    renderHubSessions(projects);
  }

  function renderHubSessions(projects: ProjectGroup[]): void {
    if (!hubSessions) return;
    projectHub.render(projects);
  }

  function renderSessionDirectory(container: HTMLElement, projects: ProjectGroup[], expanded: Map<string, boolean>, searching: boolean,
    opened?: ReadonlyMap<string, OpenSession>, totalKnownProjects = projects.length): void {
    if (opened !== undefined && !choosingDeletion && lastUnpinned?.host === activeHost) {
      const undoRecord = lastUnpinned.record;
      const bar = element("div", "rail-undo");
      const label = element("span", "", `Unpinned ${undoRecord.display_name}`);
      label.title = `Unpinned ${undoRecord.display_name}`;
      const undo = button("Undo", `Re-pin ${undoRecord.display_name}`, () => {
        lastUnpinned = undefined;
        void setProjectPinned(undoRecord, true);
      });
      const dismiss = button("×", "Dismiss unpin notice", () => {
        lastUnpinned = undefined;
        renderSessions();
      });
      bar.append(label, undo, dismiss);
      container.append(bar);
    }
    if (projects.length) {
      container.append(projectTree(projects, expanded, searching, opened));
    }
    container.append(...directoryControls());
    if (catalogError !== undefined) {
      container.append(element("p", "sidebar-message error", catalogError));
    } else if (projects.length === 0 && (directorySupported ? projectDirectory.groups.value !== undefined : sessionRows !== undefined) && !projectRead &&
        projectError === undefined && projectPage?.after == null) {
      if (!searching && projectPinSupported && opened !== undefined && totalKnownProjects > 0) {
        container.append(
          element("p", "sidebar-message", "No pinned projects"),
          button("All projects", "Browse and pin projects", () => openProjectsHub?.(), "directory-more"),
        );
      } else {
        container.append(
          element(
            "p",
            "sidebar-message",
            searching ? "No matches" : "No Projects",
          ),
        );
      }
    }
  }

  function landingConsoleState() {
    const source = api;
    const providerCmd = collectCommands(shell).find((command) => command.id === "providers")?.control;
    return {
      host: activeHost,
      projects: groupProjects().map((project) => ({
        root: project.root,
        label: project.label,
        pinned: project.record?.pinned === true,
        ...(project.count === undefined ? {} : { count: project.count }),
      })),
      canCreate: !newSessionCommand.disabled,
      canBrowseFolders: !newProjectButton.hidden,
      providerCheck: source && hostSettingsProbe
        ? async () => {
            const page = await source.hostSettings({ section: "providers", query: "", offset: 0 },
              connectionRead?.signal ? { signal: connectionRead.signal } : {});
            if (page.section !== "providers") return { configured: true };
            const availableStatuses = new Set(["Available", "Active", "Cached", "Environment key"]);
            return { configured: page.catalog.rows.some((row) => availableStatuses.has(row.status)) };
          }
        : undefined,
      subscribeSettings: (listener: () => void) => {
        hostSettingsChanges.addEventListener("change", listener);
        return () => hostSettingsChanges.removeEventListener("change", listener);
      },
      openProviders: (hostSettingsTarget?.providers || providerCmd) ? () => {
        const control = collectCommands(shell).find((command) => command.id === "providers")?.control;
        if (control && usable(shell, control)) control.click();
      } : undefined,
      browseFolders: (trigger: HTMLElement) => workspacePicker.show(trigger, activeHost),
      submitPrompt: async (text: string, projectRoot: string, sessionId: string) => {
        const client = api;
        if (!client) throw new Error("Not connected to this host.");
        const selection = revision;
        await client.createSession({
          session_id: sessionId,
          title: deriveLandingSessionTitle(text),
          ...(projectRoot ? { project_root: projectRoot } : {}),
        }, connectionRead ? { signal: connectionRead.signal } : {});
        if (api !== client) return;
        pendingInitialPrompts.set(sessionId, text);
        refreshDirectory();
        if (selection === revision) {
          setSidebar(false);
          await selectSession(sessionId, true);
        }
      },
    };
  }

  function renderWorkspaceLanding(): void {
    if (requestedSession !== undefined || !api) return;
    const restore = preserveDirectoryPosition(content, content);

    const create = button(
      "New Session",
      "New Session",
      () => openCreateSession(),
      "primary",
    );
    const projects = groupProjects();
    const searching = Boolean(search.value.trim());
    const directory = directoryControls();
    const loadingProjects = (directorySupported ? projectDirectory.groups.value === undefined : sessionRows === undefined) || projectRead !== undefined;
    if (catalogError !== undefined && !projects.length) {
      empty(
        "Couldn’t load Sessions",
        catalogError,
        button("Retry", "Retry loading Sessions", () => void loadSessions()),
        create,
      );
    } else if (loadingProjects && !projects.length) {
      empty("Loading Projects…", "");
    } else if (searching && !projects.length) {
      empty(
        "No matching Sessions",
        "Try a different search or start a new Session.",
        create,
        button("Clear search", "Clear Session search", () => {
          search.value = "";
          updateSearch();
        }),
      );
    } else {
      const nextState = landingConsoleState();
      if (!landingStack || !landingStack.isConnected || !landingConsole) {
        clearLanding();
        landingStack = element("div", "landing-stack");
        const consoleSlot = element("div", "landing-console-slot");
        landingStack.append(consoleSlot);
        content.replaceChildren(landingStack);
        landingConsole = mount(LandingConsole, { target: consoleSlot, props: nextState });
      } else {
        landingConsole.update(nextState);
      }
      if (projects.length || directory.length) {
        if (!landingHubHost || !landingHubHost.isConnected) {
          landingUnmount?.();
          landingHubHost = element("section", "ph-landing");
          landingStack.append(landingHubHost);
          landingUnmount = landingHub.mount(landingHubHost);
        }
        landingHub.render(projects);
      } else if (landingHubHost) {
        landingUnmount?.();
        landingUnmount = undefined;
        landingHubHost.remove();
        landingHubHost = undefined;
      }
    }
    restore();
  }

  async function loadSessions(): Promise<void> {
    const source = api;
    if (source === undefined) return;
    listingRead?.abort();
    const read = new AbortController();
    listingRead = read;
    catalogError = undefined;
    sidebar.setAttribute("aria-busy", "true");
    renderWorkspaceLanding();
    try {
      const rows = await source.listSessions({}, { signal: read.signal });
      if (api === source && listingRead === read) {
        sessionRows = rows;
        link.mark(directoryLinkOwner, false);
      }
    } catch (error) {
      if (api === source && listingRead === read) {
        catalogError = message(error);
        if (transientDirectoryError(error)) link.mark(directoryLinkOwner, "reconnecting");
      }
    } finally {
      if (listingRead === read) {
        listingRead = undefined;
        sidebar.removeAttribute("aria-busy");
        renderSessions();
        renderWorkspaceLanding();
      }
    }
  }

  async function loadProjects(more = false): Promise<void> {
    const source = api;
    if (!source || !projectsSupported || (more && (projectRead || pinWrite || projectPage?.after == null))) return;
    projectRead?.abort();
    const read = new AbortController();
    const original = projectPage;
    const retainRows = original?.projects.length ?? 0;
    const after = more ? original?.after : undefined;
    projectRead = read;
    projectError = undefined;
    try {
      const request = { signal: read.signal };
      let page = await source.listProjects(after == null ? {} : { after }, request);
      const projects = after != null && original ? [...original.projects, ...page.projects] : [...page.projects];
      while (projects.length < retainRows && page.after != null && api === source && projectRead === read) {
        page = await source.listProjects({ after: page.after }, request);
        projects.push(...page.projects);
      }
      if (api !== source || projectRead !== read) return;
      projectPage = { ...page, projects };
      link.mark(directoryLinkOwner, false);
    } catch (error) {
      if (api === source && projectRead === read) {
        projectError = message(error);
        if (transientDirectoryError(error)) link.mark(directoryLinkOwner, "reconnecting");
      }
    } finally {
      if (projectRead === read) {
        projectRead = undefined;
        renderSessions();
        renderWorkspaceLanding();
      }
    }
  }

  async function setProjectPinned(record: Dtos["ProjectListEntry"], pinned: boolean): Promise<void> {
    const source = api;
    const page = projectPage;
    const observed = directorySupported ? projectDirectory.catalogFor(record) : page?.projects.includes(record) ? page.revision : undefined;
    if (!source || !projectPinSupported || !observed || pinWrite) return;
    const write = { fingerprint: record.fingerprint };
    pinWrite = write;
    pinError = undefined;
    lastUnpinned = undefined;
    renderSessions();
    try {
      const receipt = await source.setProjectPinned({ fingerprint: record.fingerprint,
        expected_revision: observed, pinned });
      if (api !== source || pinWrite !== write) return;
      // Only replace the observed row. A fresh listing owns paging and any unrelated row changes.
      if (!pinned) lastUnpinned = { record: receipt.project, host: activeHost };
      if (directorySupported) projectDirectory.applyPin(record, receipt);
      else if (projectPage?.revision === observed) {
        projectPage = { ...projectPage,
          projects: projectPage.projects.map((row) => row.fingerprint === record.fingerprint ? receipt.project : row) };
      }
    } catch (error) {
      if (api !== source || pinWrite !== write) return;
      pinError = { fingerprint: record.fingerprint, message: message(error) };
    }
    if (api !== source || pinWrite !== write) return;
    renderSessions();
    renderWorkspaceLanding();
    if (directorySupported) await projectDirectory.refresh();
    else await loadProjects();
    if (api === source && pinWrite === write) {
      pinWrite = undefined;
      renderSessions();
    }
  }

  function refreshDirectory(): void {
    if (directorySupported) {
      void projectDirectory.refresh();
      return;
    }
    void loadProjects();
    void loadSessions();
  }

  function reviewArchive(flow: FlowClient): boolean {
    const {session_id,instance_id}=flow.address;
    const edition = selectedEdition?.view.session_id === session_id ? selectedEdition : flowCatalog?.cached(session_id);
    if (!historicalSessionsSupported || !api || !connectionRead || !edition?.flows.instances.some(r => r.flow.instance_id === instance_id && r.historical)) return false;
    historicalSessions.show(api, connectionRead.signal, {kind:"archive", session:session_id, instance:instance_id});
    return true;
  }

  function showLegacySession(id: string, label: string): void {
    if (historicalSessionsSupported && api && connectionRead) { historicalSessions.show(api,connectionRead.signal,{kind:"original",session:id}); return; }
    revision++;
    setOpening(false, false);
    requestedSession = id;
    requestedLegacy = true;
    selected = undefined;
    selectedEdition = undefined;
    closeConversation(false);
    windows.main();
    syncActivity();
    showSessionTitle(label);
    setStatus("");
    renderSessions();
    const block = empty("Open this Session in the terminal", "Resume it in atman to migrate its history.");
    block.append(element("code", "", `atman --continue ${id}`));
  }

  function syncOverviewDirectory(view: Dtos["SessionView"] | undefined, currentId?: string): void {
    const source = api;
    const directory = flowCatalog;
    const id = view?.session_id;
    const same = overviewSession === id;
    overviewCurrentFlow = currentId;
    if (!same) {
      overviewDirectoryGeneration++;
      overviewDirectoryRead?.abort();
      overviewDirectoryRead = undefined;
      overviewSession = id;
      overviewEdition = undefined;
      tabs.replaceChildren();
      presentFlowMap(undefined);
    }
    if (!source || !directory || !view) return;
    if (selectedEdition && id === selectedEdition.view.session_id) {
      overviewDirectoryRead?.abort();
      overviewDirectoryRead = undefined;
      renderFlows(source, selectedEdition);
      return;
    }
    const cached = overviewEdition ?? directory.cached(view.session_id);
    if (cached) renderFlows(source, cached);
    if (same) return;
    const read = new AbortController();
    overviewDirectoryRead = read;
    const signal = AbortSignal.any([connectionRead?.signal ?? lifetime.signal, read.signal]);
    const current = () => api === source && overviewDirectoryRead === read && !signal.aborted;
    void directory.readFlows(view, signal).then((edition) => {
      if (!current()) return;
      directory.store(edition);
      renderFlows(source, edition);
    }, () => {
      if (current() && !overviewEdition) {
        tabs.replaceChildren(button("Retry", "Retry Flow directory", () => {
          if (tabs.inert) return;
          overviewSession = undefined;
          syncOverviewDirectory(view, overviewCurrentFlow);
        }, "flow-tab"));
      }
    }).finally(() => {
      if (overviewDirectoryRead === read) overviewDirectoryRead = undefined;
    });
  }

  function renderFlows(source: AtmanClient, edition: SessionEdition): void {
    const { view, flows } = edition;
    if (overviewSession !== view.session_id) return;
    const target = source.session(view.session_id);
    const currentId = overviewCurrentFlow;
    if (overviewEdition === edition && renderedOverviewFlow === currentId) return;
    const previous = overviewEdition;
    overviewEdition = edition;
    renderedOverviewFlow = currentId;
    const focused = tabs.contains(document.activeElement)
      ? (document.activeElement as HTMLElement).dataset.flowAction
      : undefined;
    const selectDirectoryFlow = (id: string, label: string) => {
      if (tabs.inert || api !== source || overviewEdition !== edition) return;
      const flow = target.flow(id);
      if (view.session_id === selected?.session_id && activeWindow !== flowKey(flow)) {
        selectFlow(flow);
        showConversationTarget(content);
      } else {
        openFlowPanel(flow, label, true, view);
      }
    };
    presentFlowMap({
      entries: flows.instances.map(row => ({ address: row.flow, title: row.entry || row.flow.instance_id.slice(0, 8),
        ...(row.map ? { phase: row.map.phase, paused: row.map.paused,
          ...(row.map.parent ? { parent: row.map.parent } : {}) } : {}),
        archived: row.archived, unavailable: row.unavailable != null || !conversationSupported })),
      session: view.session_id,
      ...(currentId ? { selected: target.flow(currentId).address } : {}),
      hasRelations: flows.instances.some(row => row.map != null),
      refresh: () => { void refreshFlowMap(source, edition); },
      ...(flows.next == null ? {} : { more: () => loadFlows(source, edition) }),
      onOpen: (address) => {
        if (overviewEdition !== edition || address.session_id !== view.session_id) return;
        const row = flows.instances.find(row => row.flow.instance_id === address.instance_id);
        if (row && row.unavailable == null) selectDirectoryFlow(address.instance_id, row.entry || address.instance_id.slice(0, 8));
      },
    });
    const flowButton = (id: string, label: string) => {
      const flow = target.flow(id);
      const display = id === view.default_flow ? `${label} · Default` : label;
      const node = button(display, display, () => selectDirectoryFlow(id, label), "flow-tab");
      node.dataset.instance = id;
      node.dataset.flowAction = `select:${id}`;
      node.setAttribute("aria-pressed", String(currentId === id));
      if (!conversationSupported || view.session_id !== selected?.session_id || activeFlow?.address.instance_id === id || currentId === id) return node;
      const row = element("span", "flow-row");
      const panel = button("↗", `Open ${label} in panel`, () => {
        if (!tabs.inert) openFlowPanel(flow, label, true, view);
      }, "flow-panel-launch");
      panel.dataset.flowAction = `panel:${id}`;
      row.append(node, panel);
      return row;
    };
    const buttons = flows.instances.map((row) => {
      const id = row.flow.instance_id;
      return flowButton(id, row.entry || id.slice(0, 8));
    });
    for (const id of new Set([view.default_flow, currentId])) {
      if (id != null && !flows.instances.some((row) => row.flow.instance_id === id)) {
        buttons.unshift(flowButton(id, id.slice(0, 8)));
      }
    }
    if (flows.next != null) {
      const more = button("…", "Load more Flows", () => void loadFlows(source, edition), "flow-tab flow-more");
      more.dataset.flowAction = "more";
      buttons.push(more);
    }
    const selectedFlow = flows.instances.find(row => row.flow.instance_id === currentId);
    if (defaultFlowSupported && selectedFlow && currentId !== view.default_flow &&
        !selectedFlow.archived && selectedFlow.unavailable == null) {
      const set = button("Set as default", "Set selected Flow as the Session default", () => {
        void setDefaultFlow(source, edition, selectedFlow.flow.instance_id, set);
      }, "flow-default-action");
      set.dataset.flowAction = "default";
      set.disabled = defaultFlowRequests.has(view.session_id);
      buttons.push(set);
    }
    tabs.replaceChildren(...buttons);
    if (focused !== undefined) {
      const actions = [...tabs.querySelectorAll<HTMLButtonElement>("button[data-flow-action]")];
      const added = flows.instances.find(({ flow }) => !previous?.flows.instances.some((row) => row.flow.instance_id === flow.instance_id));
      const fallback = focused.startsWith("panel:") ? `select:${focused.slice(6)}`
        : focused === "default" ? `select:${currentId}`
        : focused === "more" && added ? `select:${added.flow.instance_id}` : undefined;
      (actions.find((node) => node.dataset.flowAction === focused) ??
        actions.find((node) => node.dataset.flowAction === fallback) ?? actions.at(-1))?.focus({ preventScroll: true });
    }
  }

  async function setDefaultFlow(source: AtmanClient, edition: SessionEdition, id: string, trigger: HTMLButtonElement): Promise<void> {
    const session = edition.view.session_id;
    const directory = flowCatalog;
    const signal = connectionRead?.signal;
    if (!directory || !signal || signal.aborted || api !== source || overviewEdition !== edition ||
        tabs.inert || overviewCurrentFlow !== id || defaultFlowRequests.has(session)) return;
    defaultFlowRequests.set(session, source);
    trigger.disabled = true;
    tabs.querySelector(".flow-default-error")?.remove();
    try {
      const { result: view } = await source.session(session).selectDefaultFlow(id, { signal });
      if (signal.aborted || api !== source) return;
      const latest = directory.cached(session) ?? edition;
      if (latest.view.catalog.sequence > view.catalog.sequence) return;
      const next = { view, flows: latest.flows };
      directory.store(next);
      if (selected?.session_id === session) {
        selected = view;
        selectedEdition = next;
      }
      if (mainSessions.has(session)) mainSessions.set(session, view);
      if (overviewSession === session) renderFlows(source, next);
      renderSessions();
    } catch {
      if (!signal.aborted && api === source && overviewSession === session) {
        const error = element("p", "flow-default-error", "Could not confirm the default Flow. Reopen the Flow Map to check.");
        error.setAttribute("role", "alert");
        tabs.append(error);
      }
    } finally {
      if (defaultFlowRequests.get(session) === source) defaultFlowRequests.delete(session);
      if (!signal.aborted && api === source && overviewSession === session) {
        const button = tabs.querySelector<HTMLButtonElement>(".flow-default-action");
        if (button) button.disabled = false;
      }
    }
  }

  async function refreshFlowMap(source: AtmanClient, edition: SessionEdition): Promise<void> {
    const signal = connectionRead?.signal;
    const directory = flowCatalog;
    if (!signal || !directory || api !== source || overviewEdition !== edition || tabs.inert ||
      overviewDirectoryRead || loadingFlowPages.has(edition)) return;
    const read = new AbortController();
    overviewDirectoryRead = read;
    try {
      const combined = AbortSignal.any([signal, read.signal]);
      const { result: view } = await source.session(edition.view.session_id).open({ signal: combined });
      const next = await directory.readFlows(view, combined);
      if (signal.aborted || read.signal.aborted || overviewDirectoryRead !== read ||
        api !== source || overviewEdition !== edition || tabs.inert || loadingFlowPages.has(edition)) return;
      if (selected?.session_id === view.session_id) {
        selected = next.view;
        selectedEdition = next;
      }
      directory.store(next);
      renderFlows(source, next);
    } catch {
      // Keep the installed page available when this optional refresh fails.
    } finally {
      if (overviewDirectoryRead === read) overviewDirectoryRead = undefined;
    }
  }

  async function loadFlows(source: AtmanClient, edition: SessionEdition): Promise<void> {
    const { view, flows } = edition;
    const before = flows.next;
    if (before == null || loadingFlowPages.has(edition) || overviewEdition !== edition || tabs.inert) return;
    const signal = connectionRead?.signal;
    if (!signal || signal.aborted) return;
    const generation = overviewDirectoryGeneration;
    const current = () => api === source && overviewEdition === edition &&
      overviewDirectoryGeneration === generation && !tabs.inert;
    loadingFlowPages.add(edition);
    const more = tabs.querySelector<HTMLButtonElement>(".flow-more");
    more?.setAttribute("aria-disabled", "true");
    try {
      const { result: page } = await source.session(view.session_id).flows({ before, limit: 50 }, { signal });
      if (!current()) return;
      const merged = mergeFlowPages(flows, page);
      const next = merged ? { view, flows: merged } : await flowCatalog?.readFlows(view, signal);
      if (!next || !current()) return;
      if (selectedEdition?.view.session_id === view.session_id) selectedEdition = next;
      flowCatalog?.store(next);
      renderFlows(source, next);
    } catch (error) {
      if (current()) setStatus(message(error), false, true);
    } finally {
      loadingFlowPages.delete(edition);
      more?.removeAttribute("aria-disabled");
    }
  }

  function installSession(source: AtmanClient, edition: SessionEdition, destination?: {
    flow: FlowClient; seed?: ConversationSeed;
  }): HTMLButtonElement | undefined {
    const { view, flows } = edition;
    const id = view.session_id;
    const sameView = selected?.session_id === id && activeFlow !== undefined;
    selected = view;
    selectedEdition = edition;
    if (!mainSessions.has(id)) sidebarProjects.set(view.project_root ?? "", true);
    mainSessions.delete(id);
    mainSessions.set(id, view);
    showSessionTitle(view.title || id.slice(0, 8), view.project_root);
    remember("session", id);
    setOpening(false, false);
    setStatus("");

    const remembered = rememberedFlows()[id];
    const target = initialFlow(view, remembered);
    if (destination) selectFlow(destination.flow, destination.seed);
    else if (!sameView) {
      if (target !== undefined) selectFlow(source.session(id).flow(target));
      else {
        closeConversation();
        if (flows.total === 0) {
          const start = button("Start conversation", "Start conversation", () => void bootstrap(start), "primary");
          empty("Start here", "", start);
          renderSessions();
          return start;
        }
        empty("Select a Flow", "Open Overview to choose a Flow.");
      }
    }
    syncActivity();
    renderSessions();
  }

  async function selectSession(id: string, prepare = false, preferred?: FlowClient): Promise<void> {
    const source = api;
    const directory = flowCatalog;
    if (!source || !directory) return;
    const request = ++revision;
    const displayed = selected;
    const cached = prepare ? undefined : directory.cached(id);
    requestedSession = id;
    requestedLegacy = false;
    setOpening(true);
    windows.main();
    renderSessions();
    if (cached) {
      installSession(source, cached, preferred && {flow: preferred});
    } else {
      if (!activeFlow) empty("Opening Session", "");
      setStatus("Opening Session", true);
    }
    try {
      const edition = await directory.refresh(id);
      if (api !== source || request !== revision) return;
      const start = installSession(source, edition, preferred && {flow: preferred});
      if (prepare && start !== undefined) await bootstrap(start);
    } catch (error) {
      if (api !== source || request !== revision) return;
      setOpening(false);
      const retry = button("Retry", "Retry opening Session", () => void selectSession(id, prepare, preferred), "primary");
      if (activeFlow) {
        requestedSession = selected?.session_id ?? displayed?.session_id;
        renderSessions();
        setStatus(message(error), false, true);
        status.append(" ", retry);
      } else {
        setStatus("");
        empty("Couldn’t open Session", message(error), retry);
      }
    }
  }

  function selectFlow(flow: FlowClient, seed?: ConversationSeed): void {
    if (openingSession) return;
    if (reviewArchive(flow)) {
      closeConversation(false);windows.main();syncActivity();
      empty("Archived conversation", "", button("Review history","Review archived conversation",()=>reviewArchive(flow)));
      return;
    }
    panelSelection++;
    if (flow.address.session_id === activeFlow?.address.session_id &&
        flow.address.instance_id === activeFlow.address.instance_id) {
      windows.main();
      return;
    }
    closeConversation(false);
    if (!conversationSupported) {
      windows.main();
      syncActivity();
      empty("Flow selected", "This host does not provide browser conversation reads.");
      return;
    }
    const read = new AbortController();
    conversationRead = read;
    activeFlow = flow;
    windows.main();
    windows.close(flowKey(flow));
    input.activate(read);
    syncActivity();
    installConversation(flow, content, read, (text, loading, failed) => {
      if (!openingSession && conversationRead === read) setStatus(text, loading, failed);
    }, selectedEdition?.flows.instances.find((row) => row.flow.instance_id === flow.address.instance_id)?.entry ||
      (selected?.default_flow === flow.address.instance_id ? "Default Flow" : flow.address.instance_id.slice(0, 8)),
    () => {
      rememberFlow(flow);
      if (projectPreviewSupported) {
        mainPreviewFlows.set(flow.address.session_id, flow);
        retainProjectPreview(flow);
      }
    }, selected, seed);
    renderSessions();
  }

  function flowKey(flow: FlowClient): string {
    return flow.address.session_id + "/" + flow.address.instance_id;
  }

  async function installWorkspace(source: AtmanClient,
    ready: Extract<Dtos["WorkspaceOpenProgress"], { state: "conversation_ready" }>,
    signal: AbortSignal, current: () => boolean): Promise<boolean> {
    return installPublishedConversation(source, ready.flow, ready.receipt, signal, current, ready.catalog);
  }

  async function installPublishedConversation(source: AtmanClient, destination: Dtos["FlowAddress"],
    activation: Dtos["FlowCursor"], signal: AbortSignal, current: () => boolean, catalog?: Dtos["FlowCursor"]): Promise<boolean> {
    const directory = flowCatalog;
    if (!directory || !current()) return false;
    const id = destination.session_id;
    const session = source.session(id);
    const flow = session.flow(destination.instance_id);
    const [{ result: view }, { result }] = await Promise.all([
      session.open({ signal }),
      flow.conversation({
        ...(draftsSupported || artifactsSupported || imagesSupported || workUsageSupported || workWorkflowSupported || toolInputSupported ? { include_source_parts: true } : {}),
        ...(toolInputSupported ? { include_tool_input: true } : {}),
        ...(workDiffsSupported ? { include_work_diffs: true } : {}),
        ...(workLogsSupported ? { include_work_logs: true } : {}),
      }, { signal }),
    ]);
    if (!current()) return false;
    if (view.session_id !== id || (catalog && (view.catalog.journal_id !== catalog.journal_id ||
        view.catalog.sequence < catalog.sequence ||
        (view.catalog.sequence === catalog.sequence && cursorId(view.catalog) !== cursorId(catalog)))) ||
        result.state !== "ready" || !await includesReceipt(flow, result.page.source.cursor, activation, signal)) {
      throw new Error("Destination conversation does not match its publication receipt.");
    }
    const edition = await directory.readFlows(view, signal);
    if (!current()) return false;
    directory.store(edition);
    revision++;
    requestedSession = id;
    requestedLegacy = false;
    installSession(source, edition, { flow, seed: { page: result.page, followingTail: true } });
    setSidebar(false);
    showConversationTarget(content);
    return true;
  }

  async function openSessionPanel(id: string, label: string): Promise<void> {
    const source = api;
    const directory = flowCatalog;
    if (!source || !directory || openingSession) return;
    if (panelRequest?.session === id && panelRequest.error === undefined && panelRequest.selection === panelSelection) return;
    const request = { session: id, selection: ++panelSelection, error: undefined as string | undefined };
    const navigation = revision;
    const current = () => panelRequest === request && request.selection === panelSelection &&
      navigation === revision && source === api && !openingSession;
    panelRequest = request;
    renderSessions();
    try {
      const { view } = await directory.refresh(id);
      if (!current()) return;
      if (view.session_id !== id || !view.default_flow) {
        request.error = "No default Flow yet. Open the Session to start a conversation.";
        return;
      }
      const target = source.session(id).flow(view.default_flow);
      if (activeFlow && flowKey(activeFlow) === flowKey(target)) return;
      if (sidebarOpen) {
        setSidebar(false);
        request.selection = panelSelection;
        // Wait for the drawer to release workspace inert before moving focus into it.
        await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
        if (!current()) return;
      }
      if (!openFlowPanel(target, label, false, view)) {
        request.error = "Close a Flow panel to open another.";
        if (narrowProjects.matches) setSidebar(true);
        request.selection = panelSelection;
      }
    } catch (error) {
      if (current()) request.error = message(error);
    } finally {
      if (panelRequest === request) {
        const show = current();
        if (!show || request.error === undefined) panelRequest = undefined;
        renderSessions();
      }
    }
  }

  function closeSession(id: string): void {
    mainSessions.delete(id);
    mainPreviewFlows.delete(id);
    projectPreviews.remove(id);
    if (panelRequest?.session === id) {
      panelSelection++;
      panelRequest = undefined;
    }
    for (const key of windowReads.keys()) if (key.startsWith(id + "/")) windows.close(key);
    if (selected?.session_id !== id) {
      if (!requestedLegacy && requestedSession === id) {
        revision++;
        if (!selected) {
          requestWorkspaceLanding();
          return;
        }
        requestedSession = selected.session_id;
        setOpening(false);
        setStatus("");
      }
      renderSessions();
      return;
    }
    const pending = openingSession && requestedSession !== id ? requestedSession : undefined;
    revision++;
    requestWorkspaceLanding();
    const next = pending ?? [...mainSessions.keys()].at(-1);
    if (next !== undefined) void selectSession(next);
  }

  function requestWorkspaceLanding(): void {
    requestedSession = undefined;
    requestedLegacy = false;
    selected = undefined;
    selectedEdition = undefined;
    closeConversation();
    remember("session");
    setOpening(false);
    setStatus("");
    tabs.replaceChildren();
    showSessionTitle("No Session selected");
    renderSessions();
    renderWorkspaceLanding();
  }

  async function promoteWindow(key: string): Promise<void> {
    const read = windowReads.get(key);
    const target = read && activityTargets.get(read);
    const directory = flowCatalog;
    const source = api;
    if (!read || !target || !directory || !source || !panelSessions.has(key)) return;
    const id = target.flow.address.session_id;
    const selection = panelSelection;
    const current = () => activeWindow === key && selection === panelSelection && api === source && !read.signal.aborted && !openingSession;
    try {
      const edition = directory.cached(id) ?? await directory.refresh(id);
      if (!current()) return;
      revision++;
      requestedSession = id;
      requestedLegacy = false;
      installSession(source, edition, {flow: target.flow});
      void showConversationTarget(content);
    } catch (error) {
      if (current()) setStatus(message(error), false, true);
    }
  }

  function openFlowPanel(flow: FlowClient, label: string, reportLimit = true, owner = selected): boolean {
    if (reviewArchive(flow)) return true;
    if (openingSession || !conversationSupported || (activeFlow && flowKey(activeFlow) === flowKey(flow))) return false;
    panelSelection++;
    const key = flowKey(flow);
    const opened = windows.open(key, label, (pane, feedback) => mountFlowPanel(flow, label, owner, pane, feedback), true);
    if (opened) {
      const pane = windows.activeContent();
      if (pane) showConversationTarget(pane);
    }
    if (!opened && reportLimit) setStatus("Close a Flow panel to open another.", false, true);
    return opened;
  }

  function mountFlowPanel(flow: FlowClient, label: string, owner: Dtos["SessionView"] | undefined,
    pane: HTMLElement, feedback: HTMLElement, seed?: ConversationSeed): () => void {
    const key = flowKey(flow);
    const read = new AbortController();
    windowReads.set(key, read);
    const retire = () => {
      read.abort();
      windowReads.delete(key);
      if (panelSessions.delete(key) && api !== undefined) {
        detachProjectPanel(flow);
        renderSessions();
      }
    };
    try {
      installConversation(flow, pane, read, (text, loading, failed) => {
        feedback.classList.toggle("error", failed ?? false);
        feedback.replaceChildren(
          ...(loading ? [element("span", "loading-mark")] : []),
          document.createTextNode(text),
        );
      }, label, () => {
        if (owner?.session_id !== flow.address.session_id || panelSessions.get(key) === owner) return;
        panelSessions.set(key, owner);
        if (projectPreviewSupported) retainProjectPreview(flow);
        sidebarProjects.set(owner.project_root ?? "", true);
        renderSessions();
      }, owner, seed);
      return retire;
    } catch (error) {
      retire();
      throw error;
    }
  }

  function openQuestionWindow(flow: FlowClient, page: Dtos["ConversationPage"], sourceRead: AbortController): void {
    const connection = connectionRead;
    if (!questionsSupported || !connection || connection.signal.aborted || openingSession || sourceRead.signal.aborted) return;
    const key = `${flow.address.session_id}/question/${flow.address.instance_id}/${page.head.branch}`;
    let question = questionWindows.get(key);
    if (!question || question.retired) {
      const binding = draftScope && bindDraft(draftScope, flow.address, page);
      question = new QuestionWindow(flow, { source: page.source, head: page.head }, connection.signal,
        binding ? { drafts: questionDrafts, binding } : undefined, questionControls);
      questionWindows.set(key, question);
    }
    const selectedQuestion = question;
    if (!windows.open(key, "Quick Ask", (pane, feedback) => {
      const read = new AbortController();
      windowReads.set(key, read);
      selectedQuestion.mount(pane, feedback, read.signal, (snapshot, actions) => input.publish(read, snapshot, actions),
        (answer, available) => bringQuestionAnswer(selectedQuestion, key, read, sourceRead, answer, available),
        (receipt, draft, reading) => installSavedQuestion(key, read, receipt, draft, reading),
        { active: () => !openingSession && !read.signal.aborted && activeWindow === key, changes: settingsFocus });
      return () => {
        const restore = activeWindow === key;
        read.abort();
        selectedQuestion.close();
        windowReads.delete(key);
        if (!selectedQuestion.remains) questionWindows.delete(key);
        if (restore) requestAnimationFrame(() => {
          const focused = activeWindow === undefined ? conversationRead : windowReads.get(activeWindow);
          if (focused === sourceRead && !sourceRead.signal.aborted)
            composer.querySelector<HTMLButtonElement>("button[aria-label='Quick Ask']")?.focus({ preventScroll: true });
        });
      };
    })) {
      if (!selectedQuestion.remains) questionWindows.delete(key);
      setStatus("Close a Flow panel to open another.", false, true);
      return;
    }
    const target = windows.activeContent();
    if (target) showConversationTarget(target);
  }

  async function installSavedQuestion(key: string, questionRead: AbortController, publication: Dtos["QuestionKeepReceipt"],
    draft: DraftContent, reading: () => Pick<ConversationMemory, "scrollTop" | "followingTail">): Promise<boolean> {
    const source = api;
    const signal = questionRead.signal;
    const selection = panelSelection;
    const current = () => api === source && !signal.aborted && !openingSession && activeWindow === key && panelSelection === selection;
    if (!source || !current()) return false;
    const session = source.session(publication.flow.session_id);
    const flow = session.flow(publication.flow.instance_id);
    const destination = flowKey(flow);
    const existingRead = activeFlow && flowKey(activeFlow) === destination ? conversationRead : windowReads.get(destination);
    const existing = existingRead && activityTargets.get(existingRead);
    if (existingRead && !existing) throw new Error("The saved Flow is still opening.");
    const firstPage = async () => {
      const { result } = await flow.conversation({
        ...(draftsSupported || artifactsSupported || imagesSupported || workUsageSupported || workWorkflowSupported || toolInputSupported ? { include_source_parts: true } : {}),
        ...(toolInputSupported ? { include_tool_input: true } : {}),
        ...(workDiffsSupported ? { include_work_diffs: true } : {}),
        ...(workLogsSupported ? { include_work_logs: true } : {}),
      }, { signal });
      if (result.state === "ready") return result.page;
    };
    const [page, { result: owner }] = await Promise.all([existing?.draft.check() ?? firstPage(), session.open({ signal })]);
    if (!current()) return false;
    if (!page) throw new Error("Could not read the saved Flow.");
    if (!await includesReceipt(flow, page.source.cursor, publication.destination, signal))
      throw new Error("Saved Flow is missing the original question receipt.");
    if (!current() || existingRead?.signal.aborted) return false;
    const carried = draft.text !== "" || draft.attachments !== undefined;
    const target = drafts.get(draftScope, flow.address, page);
    const hasDraft = target.text !== "" || target.attachments !== undefined || target.pending !== undefined || target.busy;
    if (carried && hasDraft)
      throw new Error("The saved Flow already has a draft. This question still holds its draft.");

    const label = "Saved Quick Ask";
    if (existing) {
      if (existingRead === conversationRead) windows.main();
      else windows.focus(destination);
      windows.close(key);
      showConversationTarget(existing.pane);
    } else {
      const position = reading();
      const pane = windows.replace(key, destination, label,
        (pane, feedback) => mountFlowPanel(flow, label, owner, pane, feedback, { page, followingTail: position.followingTail }));
      if (!pane?.isConnected) return false;
      pane.scrollTop = position.followingTail ? pane.scrollHeight : position.scrollTop;
    }
    if (carried) {
      target.text = draft.text;
      if (draft.attachments) target.attachments = draft.attachments;
      target.edit++;
      const savedDraft = target.persist?.();
      target.attachmentsMemoryOnly = Boolean(draft.attachments) && savedDraft !== "saved";
      if (savedDraft !== "saved") target.feedback = "The draft is available in this tab until reload.";
      target.changes.dispatchEvent(new Event("change"));
    }
    const directory = flowCatalog;
    const connection = connectionRead?.signal;
    if (directory && connection) void directory.readFlows(owner, connection).then((edition) => {
      if (api !== source || connection.aborted) return;
      directory.store(edition);
      if (selectedEdition?.view.session_id === owner.session_id) selectedEdition = edition;
      renderFlows(source, edition);
    }).catch(() => { /* The saved panel already has a verified conversation. */ });
    return true;
  }

  async function bringQuestionAnswer(question: QuestionWindow, key: string, questionRead: AbortController,
    originalRead: AbortController, answer: string, available: () => boolean): Promise<string | undefined> {
    const source = flowKey(question.flow);
    const [targetRead, target] = [...activityTargets].find(([read, view]) => read === originalRead && flowKey(view.flow) === source)
      ?? [...activityTargets].find(([, view]) => flowKey(view.flow) === source) ?? [];
    if (!targetRead || !target) return "Open the source Flow to bring this answer.";
    const selection = panelSelection;
    const signal = AbortSignal.any([questionRead.signal, targetRead.signal]);
    const current = () => !signal.aborted && available() && !openingSession && activeWindow === key && selection === panelSelection;
    if (!current()) return;
    const destination = await target.draft.check();
    if (!current()) return;
    if (!destination) return "Could not read the source branch.";
    const head = destination.head;
    if (head.branch !== question.source.head.branch) {
      if (!await confirmQuestionBring(target.label, head.branch, answer, signal) || !current()) return;
      const verified = await target.draft.check();
      if (!current()) return;
      if (!sameHistoryHead(verified?.head, head)) return "Source branch changed again. Review the target again.";
    }
    const issue = target.draft.appendQuote(head, answer);
    if (issue) return issue;
    if (targetRead === conversationRead) windows.main();
    else windows.focus(flowKey(target.flow));
    showConversationTarget(target.pane);
    composer.querySelector<HTMLTextAreaElement>("textarea[aria-label='Message']")?.focus({ preventScroll: true });
  }

  function installConversation(flow: FlowClient, pane: HTMLElement, read: AbortController,
    notify: (text: string, loading?: boolean, failed?: boolean) => void, label: string, verified?: () => void,
    view?: Dtos["SessionView"], seed?: ConversationSeed): void {
    const source = api;
    if (!source) return;
    const key = flowKey(flow);
    const cached = views.get(key);
    views.delete(key);
    read.signal.addEventListener("abort", () => { activityTargets.delete(read); link.release(read); }, { once: true });
    showConversation(flow, pane, notify, read.signal, {
      targetLabel: label, projectRoot: view?.project_root,
      ...(seed === undefined ? (cached === undefined ? {} : { cached }) : { seed }),
      ...(draftScope ? { reading: { archive: reading, scope: draftScope } } : {}),
      verified: (draftView) => {
        if (read.signal.aborted) return;
        activityTargets.set(read, { flow, label, pane, draft: draftView, ...(view === undefined ? {} : { view }) });
        verified?.();
        syncActivity();
      },
      linkDown: (down) => link.mark(read, down),
      executionChanged: () => {
        activity.invalidate(flow);
        approvals.invalidate(flow);
        if (!openingSession && (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read) {
          const target = activityTargets.get(read);
          interactions.select(target, target?.draft.head());
          interactions.invalidate(flow);
        }
        overview.invalidate(flow);
        syncWorkDetails();
      },
      live: draftsSupported, commandCompletions, nudges, courseCorrections, redirects, imagePaths, filePaths,
      artifacts: artifactsSupported,
      images: imagesSupported, messagePages: messagePagesSupported, recordedText,
      workDiffs: workDiffsSupported,
      toolInput: toolInputSupported,
      media: mediaSupported,
      previewBlock: previewBlockSupported,
      previewInteract: previewInteractSupported,
      workLogs: workLogsSupported,
      workUsage: workUsageSupported,
      workWorkflow: workWorkflowSupported,
      operator: { memory: knowledgeSupported, knowledgeEdit, knowledgeOrganize, mcp: mcpSupported, mcpBrowser, mcpConfig, mediaSettings, providers, providerTest, providerAccount, providerLogin, definitions, modelTest, storage: storageSupported, workspace: flowWorkspaceSupported, worktrees: worktreesSupported, changeWorktree: changeWorktreeSupported, inboxHistory: inboxHistorySupported,
        links: linksSupported, ...(projectPreviewsSupported && view?.project_root ? { previews: { api: source, projectRoot: view.project_root } } : {}), ...(managementSupported ? { management: source } : {}), ...(namesSupported ? { directory: source } : {}), watchers: watchersSupported, cancelWatcher: cancelWatcherSupported, saveWatcher: saveWatcherSupported, timers: timersSupported, cancelTimer: cancelTimerSupported,
        flowAt: address => source.session(address.session_id).flow(address.instance_id),
        navigateTo: (session, address) => {
          if (source !== api || read.signal.aborted) return;
          const destination = address && source.session(address.session_id).flow(address.instance_id);
          if (destination && selected?.session_id === session) selectFlow(destination);
          else void selectSession(session, false, destination);
          void showConversationTarget(content);
        },
        suggest: suggestSupported, history: searchHistorySupported, goals: goalPanelSupported, goalReceipts, refreshed: () => overview.invalidate(flow) },
      ...(approvalsSupported ? { approvals: {
        changes: approvalChanges,
        current: () => activityTargets.get(read)?.flow === flow &&
          (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read
          ? approvalView : undefined,
        review: (view, request, trigger, entry) => {
          if (read.signal.aborted || openingSession) return;
          const next = entry === "workflow" ? approvals.reviewRequest(flow, view, request) : approvals.reviewTool(flow, view, request);
          if (next) openApprovals(next, trigger);
        },
      } } : {}),
      ...(inbox === undefined ? {} : { inbox }),
      ...(historySupported ? { history } : {}),
      ...(forkSupported ? { fork: (intent, trigger, current, after) => fork.show(trigger, {
        flow, intent, label: view?.title && view.default_flow === flow.address.instance_id ? view.title : label,
        current: () => !read.signal.aborted && current(),
        after,
      }) } : {}),
      ...(forkSupported ? { openForkSource: (original) => {
        const source = api;
        if (!source) return;
        const view = panelSelection;
        const session = revision;
        const current = () => !read.signal.aborted && source === api && view === panelSelection &&
          session === revision && !openingSession;
        void installPublishedConversation(source, original.flow, original.receipt, read.signal, current)
          .catch(() => { if (current()) notify("Source conversation is unavailable.", false, true); });
      } } : {}),
      ...(questionsSupported ? { askQuestion: (page) => openQuestionWindow(flow, page, read) } : {}),
      ...(promptSuggestionsSupported ? {
        promptSuggestions: true,
        suggestionState: {
          changes: suggestionChanges,
          requireExecution: activitySupported,
          execution: () => activityTargets.get(read)?.flow === flow &&
            (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read &&
            activityView?.key === key
            ? activityView.observed : undefined,
          goal: () => activityTargets.get(read)?.flow === flow &&
            (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read &&
            overviewView?.key === key
            ? overviewView.snapshot?.goal : undefined,
          hasOpenInteraction: () => activityTargets.get(read)?.flow === flow &&
            (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read &&
            interactionView?.key.startsWith(`${key}/`)
            ? Boolean(interactionView.attention) : false,
        },
      } : {}),
      active: () => !openingSession && !read.signal.aborted &&
        (activeWindow === undefined ? conversationRead : windowReads.get(activeWindow)) === read,
      settingsFocus,
      ...(preferenceScope === undefined ? {} : { preferenceReceipt: { archive: preferenceArchive, scope: preferenceScope } }),
      draftFor: (page) => {
        const draft = drafts.get(draftScope, flow.address, page);
        const initial = pendingInitialPrompts.get(flow.address.session_id);
        if (initial !== undefined) {
          pendingInitialPrompts.delete(flow.address.session_id);
          if (draft.text === "" && !draft.pending && !draft.busy) {
            draft.text = initial;
            draft.edit++;
            draft.persist?.();
            queueMicrotask(() => {
              if (!read.signal.aborted && !openingSession && activeWindow === undefined && conversationRead === read) {
                input.sendCurrent();
              }
            });
          }
        }
        return draft;
      },
      console: (snapshot, actions) => input.publish(read, snapshot, actions),
      retain: (memory) => {
        views.delete(key);
        views.set(key, memory);
        if (views.size > 12) {
          const oldest = views.keys().next().value;
          if (oldest !== undefined) views.delete(oldest);
        }
      },
    });
  }

  async function bootstrap(start: HTMLButtonElement): Promise<void> {
    const source = api;
    const original = selected;
    if (source === undefined || original === undefined || start.disabled) return;
    const request = revision;
    start.disabled = true;
    setStatus("Preparing conversation", true);
    try {
      await source
        .session(original.session_id)
        .bootstrap({ expected_catalog: original.catalog });
      if (api === source && request === revision)
        await selectSession(original.session_id);
    } catch (error) {
      if (api === source && request === revision)
        setStatus(message(error), false, true);
    } finally {
      start.disabled = false;
    }
  }

  function dialog(title: string) {
    const node = element("dialog");
    const form = element("form", "dialog-form");
    const heading = element("div", "dialog-heading");
    heading.append(
      element("h2", "", title),
      button("×", "Close", () => node.close(), "icon"),
    );
    const error = element("p", "dialog-error");
    error.setAttribute("role", "alert");
    form.append(heading);
    node.append(form);
    document.body.append(node);
    return { node, form, error };
  }

  function field(name: string, placeholder: string, type = "text") {
    const label = element("label", "", name);
    const input = element("input");
    input.type = type;
    input.placeholder = placeholder;
    label.append(input);
    return { label, input };
  }

  const auth = dialog("Connect to this host");
  const settings = dialog("Settings");
  function canDeleteSession(id: string, opened = openedSessions().has(id)) {
    return !opened && requestedSession !== id && panelRequest?.session !== id;
  }
  let originalEditSupported = false;
  let historicalSessionsSupported = false;
  const historicalSessions=mount(HistoricalSessions,{target:document.body,props:{
    recovered:refreshDirectory,
    recordedText: () => historicalRecordedText,
    opened:(source:AtmanClient, flow:Dtos["FlowAddress"])=>{
      if(source!==api)return;
      setSidebar(false); refreshDirectory(); void selectSession(flow.session_id, false, source.session(flow.session_id).flow(flow.instance_id)); void showConversationTarget(content);
    },
  }});
  const sessionEditor = mount(SessionEditor, { target: document.body, props: {
    canDelete: canDeleteSession,
    originalEdited: (source: AtmanClient) => { if (source === api) { refreshDirectory(); syncOrigin(originSelection?.session, true); } },
    installed: (source: AtmanClient, result: Dtos["EditSessionResponse"]) => {
      if (api !== source) return;
      if (result.kind === "deleted") {
        flowCatalog?.forget(result.session_id);
        if (openedSessions().has(result.session_id) || requestedSession === result.session_id) closeSession(result.session_id);
      } else {
        const view = result.view;
        const id = view.session_id;
        const previous = flowCatalog?.cached(id) ?? (selected?.session_id === id ? selectedEdition : undefined);
        if (!previous || previous.view.catalog.sequence <= view.catalog.sequence) {
          const edition = previous && { ...previous, view };
          if (edition) flowCatalog?.store(edition);
          if (mainSessions.has(id)) mainSessions.set(id, view);
          for (const [key, owner] of panelSessions) if (owner.session_id === id) panelSessions.set(key, view);
          for (const target of activityTargets.values()) if (target.view?.session_id === id) target.view = view;
          if (selected?.session_id === id) {
            selected = view;
            if (edition) selectedEdition = edition;
            showSessionTitle(view.title || id.slice(0, 8), view.project_root);
          }
          if (overviewSession === id && edition) renderFlows(source, edition);
          sidebarProjects.set(view.project_root ?? "", true);
          syncActivity();
        }
      }
      refreshDirectory();
    },
  } });
  function openEditor(id: string, title: string, mode: "rename" | "move" | "delete" | "name", instance?: string): void {
    const signal = connectionRead?.signal;
    if (!sessionEditSupported || !api || !signal || signal.aborted) return;
    const projects = groupProjects().map(project => project.root).filter(Boolean);
    sessionEditor.show({ id, api, signal, autoName: autoNameSupported, instance }, title,
      mode === "name" ? "rename" : mode, projects, mode === "name");
  }
  const deviceManager = mount(DeviceManager, { target: document.body });
  settings.node.setAttribute("aria-label", "Settings");
  const coAuthorCommand = button("Commit co-author", "Commit co-author", () => openSettings(true), "command-action");
  coAuthorCommand.dataset.command = "co-author";
  coAuthorCommand.disabled = true;
  shell.append(coAuthorCommand);
  const coAuthorRow = element("div", "setting-switch-row");
  const coAuthor = button("…", "Commit co-author", () => {
    if (coAuthorValue !== undefined) void loadCoAuthor(!coAuthorValue);
  });
  coAuthor.setAttribute("role", "switch");
  coAuthor.setAttribute("aria-checked", "false");
  const coAuthorStatus = element("p", "setting-switch-status");
  coAuthorStatus.setAttribute("role", "status");
  const refreshSettings = button("Refresh", "Refresh settings", () => void loadCoAuthor());
  refreshSettings.hidden = true;
  coAuthorRow.append(element("span", "", "Commit co-author"), coAuthor);
  const appearanceRow = element("div", "setting-theme-row");
  const appearanceChoices = element("div", "tabs");
  appearanceChoices.setAttribute("role", "group");
  appearanceChoices.setAttribute("aria-label", "Appearance");
  appearanceRow.append(element("span", "", "Appearance"), appearanceChoices);
  const settingsLinks = element("div", "setting-links");
  const workbenchLinks = element("div", "setting-links setting-workbench");
  settings.form.append(appearanceRow, settingsLinks, coAuthorRow, coAuthorStatus, refreshSettings, workbenchLinks);
  let coAuthorValue: boolean | undefined;
  let settingsRequest: AbortController | undefined;
  let coAuthorFocusFrom: Element | null = null;

  async function loadCoAuthor(next?: boolean): Promise<void> {
    const source = api;
    if (!source || settingsRequest || !coAuthorSupported) return;
    const request = new AbortController();
    settingsRequest = request;
    if (next === undefined) coAuthorValue = undefined;
    coAuthor.disabled = true;
    coAuthorRow.hidden = coAuthorValue === undefined;
    refreshSettings.hidden = true;
    coAuthorStatus.textContent = next === undefined ? "Loading…" : "Saving…";
    const isCurrent = () => api === source && settingsRequest === request && !request.signal.aborted;
    try {
      const options = { signal: request.signal };
      const result = await (next === undefined ? source.gitCoAuthor(options) : source.setGitCoAuthor(next, options));
      if (!isCurrent()) return;
      coAuthorValue = result.enabled;
      coAuthorStatus.textContent = "Applies to all Sessions on this host.";
    } catch {
      if (!isCurrent()) return;
      coAuthorValue = undefined;
      coAuthorStatus.textContent = next === undefined ? "Could not load settings." : "Save unconfirmed. Refresh to check the current setting.";
      refreshSettings.hidden = false;
    } finally {
      if (isCurrent()) {
        settingsRequest = undefined;
        coAuthor.disabled = coAuthorValue === undefined;
        coAuthorRow.hidden = coAuthorValue === undefined;
        coAuthor.textContent = coAuthorValue ? "On" : "Off";
        coAuthor.setAttribute("aria-checked", String(coAuthorValue === true));
        if (coAuthorFocusFrom && settings.node.open && document.activeElement === coAuthorFocusFrom)
          (coAuthor.disabled ? refreshSettings : coAuthor).focus();
        coAuthorFocusFrom = null;
      }
    }
  }
  const credential = field("Daemon token", "Paste auth_token", "password");
  credential.input.autocomplete = "off";
  credential.input.required = true;
  const connectButton = element("button", "primary", "Connect");
  connectButton.type = "submit";
  auth.form.append(
    element(
      "p",
      "dialog-copy",
      `Use the auth_token from ${location.host}’s daemon.toml (run \`atman daemon token\` on the host). This tab remembers your connection across refreshes.`,
    ),
    credential.label,
    auth.error,
    connectButton,
  );
  let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  let reconnectDelay = 2_000;
  let reconnectToken: string | undefined;
  let authRotated = false;
  function clearStartupRetry(): void {
    if (reconnectTimer !== undefined) clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
    reconnectToken = undefined;
    reconnectDelay = 2_000;
  }
  function scheduleStartupRetry(token: string): void {
    clearStartupRetry();
    reconnectToken = token;
    const delay = reconnectDelay;
    reconnectDelay = Math.min(15_000, reconnectDelay * 2);
    reconnectTimer = setTimeout(() => {
      reconnectTimer = undefined;
      if (api === undefined && reconnectToken === token && !auth.node.open) {
        void connect(token, true);
      }
    }, delay);
  }
  function transientConnectFailure(error: unknown): boolean {
    if (!(error instanceof ClientError)) return false;
    return error.kind === "transport" || error.kind === "timeout"
      || (error.kind === "http" && (error.status === 408 || error.status === 429 || (error.status !== undefined && error.status >= 500)));
  }
  auth.form.addEventListener("submit", (event) => {
    event.preventDefault();
    void connect(credential.input.value.trim());
  });

  async function connect(token: string, automatic = false): Promise<void> {
    if (!automatic) clearStartupRetry();
    const attempt = ++connectionRevision;
    retireProjectPreviews();
    connectionRead?.abort();
    const connection = new AbortController();
    connectionRead = connection;
    connectButton.disabled = true;
    connectButton.textContent = "Connecting…";
    auth.error.textContent = "";
    connectionState.textContent = "Connecting…";
    if (!auth.node.open) empty("Connecting…", "");
    let unauthorized = false;
    let hostUnauthorized = false;
    const hostBase = new URL("./", location.href).href;
    const activeEndpoint = activeHost === "local" ? hostBase : `${hostBase}hosts/${encodeURIComponent(activeHost)}/`;
    try {
      const transport = new HttpClient({
        endpoint: activeEndpoint,
        token,
        contract,
        onHostGenerationChange: () => {
          if (attempt !== connectionRevision || api === undefined) return;
          setStatus("Host restarted — refreshed workspace.");
          refreshDirectory();
        },
        fetch: async (input, init) => {
          const response = await fetch(input, init);
          if (response.status === 401) {
            if (activeHost === "local") {
              unauthorized = true;
              if (attempt === connectionRevision && api !== undefined) {
                disconnect("The connection credential has expired or is invalid.");
              }
            } else {
              hostUnauthorized = true;
              if (attempt === connectionRevision && api !== undefined) {
                teardownConnection({ clearSession: false, clearToken: false });
                if (hostButton) hostButton.hidden = false;
                empty(
                  `Authentication failed for @${activeHost}`,
                  "The remote host rejected the configured credential (HTTP 401). Check hosts.toml on the local daemon or switch back to local.",
                  button("Manage Hosts", "Manage Hosts", () => {
                    if (!hostDialog.node.open) hostDialog.node.showModal();
                    void renderHostDialog();
                  }, "primary"),
                  button("Switch to local", "Switch back to local host", () => switchHost("local")),
                  button("Enter local token", "Enter local daemon token", () => { clearStartupRetry(); auth.node.showModal(); }),
                );
              }
            }
          }
          return response;
        },
      });
      const source = new AtmanClient(transport);
      const negotiated = await source.capabilities({ signal: connection.signal });
      if (attempt !== connectionRevision) return;
      if (!authRotated && (originalCredential ?? saved("token")) !== token) {
        remember("session");
        remember("flows");
        remember("draftScope");
        drafts.clear();
      }
      authRotated = false;
      clearStartupRetry();
      originalCredential = token;
      const storedScope = saved("draftScope");
      try {
        draftScope = storedScope === undefined ? crypto.randomUUID() : canonicalUuid(storedScope);
      } catch {
        draftScope = crypto.randomUUID();
      }
      remember("draftScope", draftScope);
      api = source;
      devicesButton.hidden = true;
      if (activeHost === "local") {
        const probeSignal = connection.signal;
        void deviceAdmin(token, new URL("./", location.href).href).list(probeSignal).then(
          () => {
            if (attempt === connectionRevision && api === source && activeHost === "local" && !probeSignal.aborted) {
              devicesButton.hidden = false;
            }
          },
          (error: unknown) => {
            if (attempt !== connectionRevision || api !== source || activeHost !== "local" || probeSignal.aborted) return;
            if (!(error instanceof ClientError && error.status === 404)) {
              devicesButton.hidden = false;
            }
          },
        );
      }
      if (hostButton) hostButton.hidden = false;
      syncHostBadge();
      flowCatalog = new SessionCatalog(source, connection.signal);
      remember("token", token);
      conversationSupported =
        negotiated.methods["flow.conversation"]?.revision === 1;
      projectsSupported = negotiated.methods["project.list"]?.revision === 1;
      projectPinSupported = projectsSupported && negotiated.methods["project.set_pinned"]?.revision === 1;
      projectEditSupported = projectsSupported && negotiated.methods["project.edit"]?.revision === 1;
      overviewSupported = negotiated.methods["flow.overview"]?.revision === 1;
      overview.resourcesSupported(negotiated.methods["flow.overview_resources"]?.revision === 1);
      activitySupported = negotiated.methods["flow.execution"]?.revision === 1;
      approvalsSupported = negotiated.methods["flow.approval_queue"]?.revision === 1;
      if (approvalsSupported) approvals.connect(negotiated.methods.resolve_permission_requests?.revision === 1);
      draftsSupported = negotiated.methods["flow.drafts"]?.revision === 1;
      const available = (method: string) => negotiated.methods[method]?.revision === 1;
      terminalsSupported = ["flow.terminals", "flow.terminal_screen", "flow.terminal_resize"].every(available);
      terminalStopSupported = terminalsSupported && available("flow.terminal_stop");
      timersSupported = available("flow.timers");
      cancelTimerSupported = timersSupported && available("flow.cancel_timer");
      originalEditSupported = ["history.original_review","history.original_edit"].every(available);
      originSupported = originalEditSupported && available("history.continuation_origin");
      historicalSessionsSupported=["history.session_review","history.session_continue"].every(available);
      indexedHistoryButton.hidden=!historicalSessionsSupported || !["history.index_list","history.index_review","history.index_recover"].every(available);
      defaultFlowSupported = available("session.select_flow");
      autoNameSupported = available("session.auto_name");
      sessionEditSupported = available("session.edit") && available("session.open");
      deleteSessionCommand.disabled = !sessionEditSupported && !originalEditSupported;
      if (conversationSupported && available("flow.interactions")) interactions.connect(draftScope, connection.signal,
        available("flow.interaction_reply") && available("flow.interaction_status"), available("flow.compact_result"), available("flow.compact_start"));
      artifactsSupported = conversationSupported && available("flow.conversation_artifact");
      recordedText = conversationSupported && available("flow.recorded_message");
      historicalRecordedText = available("history.recorded_message");
      messagePagesSupported = recordedText || (conversationSupported && available("flow.conversation_message"));
      imagesSupported = conversationSupported && available("flow.conversation_image");
      workDiffsSupported = conversationSupported && available("flow.conversation_diff");
      toolInputSupported = conversationSupported && !!negotiated.methods["flow.conversation"]?.features?.includes("tool_input");
      mediaSupported = available("flow.media");
      previewBlockSupported = available("flow.preview_block");
      previewInteractSupported = previewBlockSupported && available("flow.preview_interact");
      projectPreviewsSupported = available("project.preview_topics") && available("project.preview_topic");
      workLogsSupported = conversationSupported && available("flow.conversation_log");
      workUsageSupported = conversationSupported && available("flow.conversation_usage");
      knowledgeSupported = available("flow.knowledge");
      knowledgeOrganize = available("flow.knowledge_organize");
      knowledgeEdit = available("flow.knowledge_edit");
      suggestSupported = available("flow.suggest");
      filePaths = available("flow.path_completions");
      imagePaths = filePaths || available("flow.image_paths");
      commandCompletions = available("flow.command_completions");
      nudges = available("flow.nudge");
      courseCorrections = available("flow.course_correct");
      redirects = available("flow.redirect");
      storageSupported = available("flow.project_storage") && available("flow.project_storage.set");
      flowWorkspaceSupported = available("flow.workspace");
      worktreesSupported = available("worktrees.directory") && available("worktrees.registry");
      changeWorktreeSupported = available("worktrees.change");
      inboxHistorySupported = available("flow.inbox_history");
      linksSupported = available("flow.links");
      namesSupported = available("list_sessions") && available("session.flows");
      managementSupported = ["management.get", "management.open", "management.select", "session.flows"].every(available);
      watchersSupported = available("flow.watchers") && available("flow.watch_directory");
      cancelWatcherSupported = available("flow.cancel_watcher");
      saveWatcherSupported = available("flow.save_watcher");
      modelTest = available("flow.model_test");
      providerTest = available("flow.provider_test");
      providerAccount = available("flow.provider_account");
      providerLogin = available("flow.provider_login") && available("flow.provider_login_status");
      providers = available("flow.providers") && available("flow.provider_edit");
      definitions = available("flow.model_definitions") && available("flow.model_definition_edit");
      mcpConfig = available("flow.mcp_config") && available("flow.mcp_config_edit") && available("flow.mcp_test");
      mediaSettings = available("flow.media_settings") && available("flow.media_settings_edit");
      mcpBrowser = available("flow.mcp_browse") && available("flow.mcp_reload");
      mcpSupported = available("flow.overview_resources");
      searchHistorySupported = available("flow.history_search");
      goalPanelSupported = available("flow.goal_panel") && available("flow.goal_edit");
      workWorkflowSupported = conversationSupported && available("flow.conversation_workflow");
      directorySupported = available("project.directory");
      if (directorySupported) projectDirectory.bind(source, connection.signal);
      projectPreviewSupported = conversationSupported && available("flow.preview");
      const workspaceSupported = projectsSupported && conversationSupported && ["project.workspaceRoots", "project.workspaceFolders",
        "project.openWorkspace", "project.workspaceOpenStatus", "session.open", "session.flows", "flow.events"].every(available);
      const canCreateSession = available("session.create");
      newProjectButton.hidden = !(workspaceSupported || canCreateSession);
      if (workspaceSupported || canCreateSession) {
        workspacePicker.bind({ api: source, scope: draftScope, signal: connection.signal, rootsSupported: workspaceSupported });
      }
      questionsSupported = conversationSupported && questionMethods.every(available);
      questionControls = { stop: questionsSupported && questionStopMethods.every(available),
        refresh: questionsSupported && questionRefreshMethods.every(available), keep: questionsSupported && questionKeepMethods.every(available),
        models: questionsSupported && questionModelMethods.every(available), live: questionsSupported && available(questionLiveMethod),
        images: questionsSupported && available(questionImageMethod),
        promptSuggestions: questionsSupported && available(questionPromptSuggestionMethod) };
      promptSuggestionsSupported = conversationSupported && available("flow.prompt_suggestion");
      promptSuggestionSettingSupported = ["settings.prompt_suggestion", "settings.prompt_suggestion.set"].every(available);
      if (promptSuggestionSettingSupported) {
        setPromptSuggestionHostSync((enabled) => {
          if (api === source && !connection.signal.aborted) {
            void source.setPromptSuggestionSetting(enabled, { signal: connection.signal }).catch((err: unknown) => {
              if (api === source && !connection.signal.aborted) {
                setStatus(`Could not save prompt suggestion setting: ${message(err)}`);
              }
            });
          }
        });
        void source.promptSuggestionSetting({ signal: connection.signal }).then((setting) => {
          if (api === source && !connection.signal.aborted) syncPromptSuggestionFromHost(setting.enabled);
        }).catch(() => {});
      } else {
        setPromptSuggestionHostSync(undefined);
      }
      newSessionCommand.disabled = !available("session.create");
      const hasHostSettings = available("host.settings");
      hostSettingsProbe = hasHostSettings;
      const hostProviders = hasHostSettings && available("host.provider.edit");
      const hostProviderAccount = hostProviders && available("host.provider.account");
      const hostDefinitions = hasHostSettings && available("host.model_definitions.edit");
      const hostMcp = hasHostSettings && available("host.mcp.edit");
      const hostMedia = hasHostSettings && available("host.media.edit");
      hostSettingsTarget = hasHostSettings && (hostProviders || hostDefinitions || hostMcp || hostMedia)
        ? {
            api: source,
            providers: hostProviders,
            providerAccount: hostProviderAccount,
            definitions: hostDefinitions,
            mcpConfig: hostMcp,
            mediaSettings: hostMedia,
            catalogChanged: () => hostSettingsChanges.dispatchEvent(new Event("change")),
            current: () => api === source && !connection.signal.aborted,
          }
        : undefined;
      presentHostSettings?.(hostSettingsTarget, false);
      coAuthorSupported = ["settings.git_co_author", "settings.git_co_author.set"].every(available);
      coAuthorCommand.disabled = !coAuthorSupported;
      settingsButton.hidden = false;
      preferenceScope = ["flow.composer.prepare", "flow.composer.preference.set", "flow.composer.preference.status"].every(available)
        ? draftScope : undefined;
      if (preferenceScope) preferenceArchive.connect(preferenceScope);
      inbox = conversationSupported && available("flow.inbox") ?
        { pending: new Map(), edits: available("flow.inbox_edit") } : undefined;
      historySupported = conversationSupported && ["flow.events", "flow.history_branches", "flow.history_review",
        "flow.history_begin", "flow.history_stop", "flow.history_apply", "flow.history_abort", "flow.history_status"].every(available);
      if (historySupported) history.connect(draftScope, connection.signal, available("flow.history_recover_input"),
        available("flow.history_release_hold"));
      forkSupported = conversationSupported && ["flow.fork_source_review", "session.fork_create", "session.fork_status",
        "session.open", "session.flows", "flow.events"].every(available);
      if (forkSupported) fork.bind({ flow: (address) => source.flow(address), scope: draftScope, signal: connection.signal });
      if (activitySupported) activity.connect(draftScope, negotiated.methods["flow.control"]?.revision === 1);
      presentFlowHub({ mountSessions: mountHubSessions, signal: connection.signal,
        composeControls: ["flow.control_batch", "flow.execution"].every(available),
        ...(["flow.control_history", "flow.control_status"].every(available) ? { controls: source } : {}) });
      credential.input.value = "";
      disconnectButton.hidden = false;
      refreshButton.hidden = false;
      syncHostBadge();
      connectionState.textContent = "Connected";
      auth.node.close();
      refreshDirectory();
      const requestedSession = (() => {
        const raw = new URLSearchParams(location.search).get("session")?.trim();
        if (!raw || !/^[0-9a-fA-F-]{36}$/.test(raw)) return undefined;
        const nextUrl = new URL(location.href);
        nextUrl.searchParams.delete("session");
        window.history.replaceState(window.history.state, "", nextUrl.pathname + nextUrl.search + nextUrl.hash);
        return raw;
      })();
      const initialSession = requestedSession ?? saved("session");
      if (initialSession !== undefined) void selectSession(initialSession);
    } catch (error) {
      if (attempt !== connectionRevision) return;
      connectionState.textContent = "Disconnected";
      disconnectButton.hidden = true;
      refreshButton.hidden = true;
      if (hostButton) hostButton.hidden = activeHost === "local";
      if (unauthorized && activeHost === "local" && saved("token") === token) remember("token");
      const isCapabilityMismatch = error instanceof ClientError && error.kind === "capability";
      const isRemoteAuthFailure = activeHost !== "local" && (hostUnauthorized || (error instanceof ClientError && error.kind === "http" && error.status === 401));
      if (isCapabilityMismatch) {
        auth.node.close();
        empty(
          "Web client update required",
          `${message(error)} Reload the page to load the updated bundle.`,
          button("Reload page", "Reload page", () => location.reload(), "primary"),
          ...(activeHost !== "local"
            ? [button("Switch to local", "Switch back to local host", () => switchHost("local"))]
            : []),
        );
      } else if (isRemoteAuthFailure) {
        auth.node.close();
        empty(
          `Authentication failed for @${activeHost}`,
          `${message(error)} Check the remote token configured in hosts.toml on the local daemon or switch back to local.`,
          button("Manage Hosts", "Manage Hosts", () => {
            if (!hostDialog.node.open) hostDialog.node.showModal();
            void renderHostDialog();
          }, "primary"),
          button("Switch to local", "Switch back to local host", () => switchHost("local")),
          button("Enter local token", "Enter local daemon token", () => { clearStartupRetry(); auth.node.showModal(); }),
        );
      } else if (auth.node.open || unauthorized) {
        renderDisconnected();
        if (!auth.node.open) auth.node.showModal();
        auth.error.textContent = unauthorized ? "The daemon token is invalid." : message(error);
        // The dialog keeps the field, so the next try can be typed at once.
        credential.input.focus();
        credential.input.select();
      } else {
        const canRetry = transientConnectFailure(error);
        const actions = [
          button("Retry", "Retry connection", () => void connect(token), "primary"),
          ...(activeHost !== "local"
            ? [button("Switch to local", "Switch back to local host", () => switchHost("local"))]
            : []),
          button("Enter token", "Connect to this host", () => { clearStartupRetry(); auth.node.showModal(); }),
        ];
        empty(
          activeHost === "local" ? "Couldn’t reconnect" : `Couldn’t connect to @${activeHost}`,
          canRetry ? `${message(error)} Retrying automatically…` : message(error),
          ...actions,
        );
        if (canRetry) scheduleStartupRetry(token);
      }
    } finally {
      if (attempt === connectionRevision) {
        connectButton.disabled = false;
        connectButton.textContent = "Connect";
      }
    }
  }

  const creation = dialog("New Session");
  const createDialog = creation.node;
  const title = field("Title", "Untitled Session");
  const directory = field("Project directory", "Host directory (optional)");
  const createProjects = element("div", "create-project-chips");
  const createActions = element("div", "dialog-actions");
  const browseCreateFolder = button("Browse folders…", "Browse folders on host", () => {
    createDialog.close();
    workspacePicker.show(newProjectButton, activeHost);
  });
  const createButton = element("button", "primary", "Create");
  createButton.type = "submit";
  createActions.append(browseCreateFolder, createButton);
  creation.form.append(
    title.label,
    directory.label,
    createProjects,
    creation.error,
    createActions,
  );
  /**
   * New Session. The directory starts as the project asked for, else the selected Session's project. From a project's own
   * + nothing is left to ask, so the Session is created at once, as in the terminal (new_session.rs: no form when the
   * project is already the right one); a failure opens the form with the reason. Otherwise the Title field has the focus.
   */
  function openCreateSession(project?: string, immediate = false): void {
    if (api === undefined) return;
    if (!pendingCreate) directory.input.value = project ?? selected?.project_root ?? "";
    if (immediate && project && !pendingCreate && !createDialog.open) {
      title.input.value = "";
      creation.form.requestSubmit();
      return;
    }
    const known = groupProjects().map((entry) => entry.root).filter(Boolean).slice(0, 6);
    createProjects.replaceChildren(...known.map((rootPath) => {
      const label = rootPath.split(/[/\\]/).filter(Boolean).at(-1) || rootPath;
      const chip = button(label, rootPath, () => {
        directory.input.value = rootPath;
        title.input.focus();
      });
      chip.title = rootPath;
      return chip;
    }));
    createProjects.hidden = known.length === 0;
    browseCreateFolder.hidden = newProjectButton.hidden;
    if (!createDialog.open) createDialog.showModal();
    title.input.focus();
  }
  let pendingCreate:
    | {
        source: AtmanClient;
        selection: number;
        request: Dtos["CreateSessionRequest"];
      }
    | undefined;
  creation.form.addEventListener("submit", (event) => {
    event.preventDefault();
    const source = api;
    if (source === undefined) return;
    if (pendingCreate === undefined) {
      const project = directory.input.value.trim();
      pendingCreate = {
        source,
        selection: revision,
        request: {
          session_id: crypto.randomUUID(),
          title: title.input.value.trim() || "Untitled Session",
          ...(project ? { project_root: project } : {}),
        },
      };
    }
    const original = pendingCreate;
    if (original.source !== source) return;
    createButton.disabled = true;
    title.input.readOnly = true;
    directory.input.readOnly = true;
    creation.error.textContent = "";
    void source
      .createSession(original.request)
      .then(async () => {
        if (api !== source || pendingCreate !== original) return;
        pendingCreate = undefined;
        createDialog.close();
        title.input.value = "";
        directory.input.value = "";
        title.input.readOnly = false;
        directory.input.readOnly = false;
        createButton.textContent = "Create";
        refreshDirectory();
        if (original.selection === revision) {
          setSidebar(false);
          await selectSession(original.request.session_id, true);
        }
      })
      .catch((error: unknown) => {
        if (api !== source || pendingCreate !== original) return;
        creation.error.textContent = message(error);
        if (!createDialog.open) createDialog.showModal();
        if (error instanceof ClientError && error.outcome === "not_sent") {
          pendingCreate = undefined;
          title.input.readOnly = false;
          directory.input.readOnly = false;
        } else createButton.textContent = "Retry original creation";
      })
      .finally(() => {
        if (api === source) createButton.disabled = false;
      });
  });

  function teardownConnection(opts: { clearSession: boolean; clearToken: boolean; reason?: string }): void {
    connectionRevision++;
    clearPreviewBlockCache();
    clearLanding();
    pendingInitialPrompts.clear();
    hostSettingsProbe = false;
    hostSettingsTarget = undefined;
    presentHostSettings?.(undefined, false);
    presentFlowHub(undefined);
    retireProjectPreviews();
    workspacePicker.unbind(opts.clearSession);
    newProjectButton.hidden = true;
    devicesButton.hidden = true;
    settingsRequest?.abort();
    settingsRequest = undefined;
    coAuthorValue = undefined;
    settings.node.close();
    newSessionCommand.disabled = true;
    settingsButton.hidden = true;
    overviewSupported = false;
    overview.resourcesSupported(false);
    defaultFlowSupported = false;
    deleteSessionCommand.disabled = coAuthorCommand.disabled = true;
    choosingDeletion = false; deleteGuide.hidden = true;
    autoNameSupported = sessionEditSupported = false;
    sessionEditor.dismiss(); historicalSessions.dismiss(); originSupported=false; syncOrigin(); originalEditSupported=false; historicalSessionsSupported=false; indexedHistoryButton.hidden=true;
    defaultFlowRequests.clear();
    overview.select(undefined);
    activitySupported = false;
    terminalsSupported = false;
    presentTerminals(undefined);
    draftsSupported = false;
    artifactsSupported = false;
    imagesSupported = false;
    messagePagesSupported = recordedText = historicalRecordedText = false;
    workDiffsSupported = false;
    workLogsSupported = false;
    workUsageSupported = false;
    workWorkflowSupported = false;
    nudges = false;
    courseCorrections = false;
    redirects = false;
    flowWorkspaceSupported = false;
    worktreesSupported = changeWorktreeSupported = false;
    inboxHistorySupported = false;
    linksSupported = managementSupported = namesSupported = watchersSupported = cancelWatcherSupported = saveWatcherSupported = false;
    terminalStopSupported = timersSupported = cancelTimerSupported = false;
    previewBlockSupported = previewInteractSupported = projectPreviewsSupported = projectPreviewSupported = false;
    coAuthorSupported = promptSuggestionsSupported = promptSuggestionSettingSupported = filePaths = imagePaths = commandCompletions = suggestSupported = storageSupported = modelTest = providerLogin = providerAccount = providerTest = providers = definitions = mcpConfig = mediaSettings = mcpBrowser = knowledgeOrganize = knowledgeEdit = knowledgeSupported = mcpSupported = searchHistorySupported = goalPanelSupported = false; pendingGoals.clear();
    setPromptSuggestionHostSync(undefined);
    presentUsage(undefined);
    presentLogs(undefined);
    historySupported = false;
    forkSupported = false;
    inbox = undefined;
    history.disconnect();
    fork.unbind(opts.clearSession);
    activity.disconnect();
    approvalsSupported = false;
    approvals.disconnect();
    interactions.disconnect(opts.clearSession);
    if (opts.clearToken) remember("token");
    clearStartupRetry();
    authRotated = Boolean(opts.reason) || !opts.clearToken;
    if (opts.clearSession && opts.clearToken) {
      remember("session");
      remember("flows");
      remember("draftScope");
      originalCredential = undefined;
    }
    connectionRead?.abort();
    connectionRead = undefined;
    flowCatalog = undefined;
    api = undefined;
    if (opts.clearToken) {
      credential.input.value = "";
      auth.error.textContent = "";
    }
    connectButton.disabled = false;
    revision++;
    listingRead?.abort();
    listingRead = undefined;
    projectRead?.abort();
    projectRead = undefined;
    sidebar.removeAttribute("aria-busy");
    search.value = "";
    setSidebar(false);
    setOpening(false);
    requestedSession = undefined;
    requestedLegacy = false;
    selected = undefined;
    selectedEdition = undefined;
    panelRequest = undefined;
    closeConversation();
    windows.reset();
    questionWindows.clear();
    questionsSupported = false;
    questionControls = { stop: false, refresh: false, keep: false, models: false, live: false, images: false, promptSuggestions: false };
    mainSessions.clear();
    draftScope = undefined;
    preferenceScope = undefined;
    if (opts.clearSession && opts.clearToken) drafts.clear();
    views.clear();
    conversationSupported = false;
    pendingCreate = undefined;
    title.input.readOnly = false;
    directory.input.readOnly = false;
    createButton.disabled = false;
    createButton.textContent = "Create";
    createDialog.close();
    sessionRows = undefined;
    projectPage = undefined;
    link.release(directoryLinkOwner);
    projectDirectory.close();
    directorySupported = false;
    projectsSupported = false;
    projectPinSupported = false;
    projectEditSupported = false;
    pinWrite = undefined;
    pinError = undefined;
    lastUnpinned = undefined;
    projectError = undefined;
    catalogError = undefined;
    sidebarProjects.clear();
    workspaceProjects.clear();
    hubProjects.clear();
    sessions.replaceChildren();
    tabs.replaceChildren();
    showSessionTitle("No Session selected");
    connectionState.textContent = "Disconnected";
    disconnectButton.hidden = true;
    refreshButton.hidden = true;
  }

  function disconnect(reason = ""): void {
    teardownConnection({ clearSession: !reason, clearToken: true, reason });
    if (hostButton) hostButton.hidden = true;
    syncHostBadge();
    setStatus("");
    renderDisconnected();
    if (!auth.node.open) auth.node.showModal();
    auth.error.textContent = reason;
  }

  function renderDisconnected(): void {
    empty(
      "Your workspace",
      "Connect to browse this host’s Sessions.",
      button(
        "Connect",
        "Connect to this host",
        () => auth.node.showModal(),
        "primary",
      ),
    );
  }

  const listener = { signal: lifetime.signal };
  document.addEventListener("visibilitychange", () => {
    overview.documentVisibilityChanged();
    if (document.visibilityState === "visible" && api === undefined && reconnectToken !== undefined && !auth.node.open) {
      reconnectDelay = 2_000;
      void connect(reconnectToken, true);
    }
  }, listener);
  window.addEventListener("online", () => {
    if (api === undefined && reconnectToken !== undefined && !auth.node.open) {
      reconnectDelay = 2_000;
      void connect(reconnectToken, true);
    } else if (api !== undefined) {
      refreshDirectory();
    }
  }, listener);
  window.addEventListener("pagehide", () => {
    for (const question of questionWindows.values()) question.flushDraft();
  }, listener);
  window.addEventListener("focus", () => settingsFocus.dispatchEvent(new Event("change")), listener);
  narrowProjects.addEventListener("change", updateSidebarToggle, listener);
  updateSidebarToggle();
  sidebarToggle.addEventListener("click", () => {
    if (!narrowProjects.matches) setDesktopSidebar(!desktopSidebarOpen);
    else if (sidebarOpen) setSidebar(false);
    else focusProjectSearch();
  }, listener);
  const hostDialog = dialog("Hosts (hosts.toml)");
  const hostList = element("div", "host-catalog-list");
  const hostSshSection = element("div", "host-catalog-list");
  const hostScanSshButton = button("Scan ~/.ssh/config", "Scan ~/.ssh/config for SSH hosts", () => {
    void renderSshScanList();
  });
  const hostAddAlias = field("Alias", "build");
  const hostAddEndpoint = field("Endpoint (ssh://[user@]host, https://..., or loopback http://...)", "ssh://gpu-box or https://build.example.com/");
  const hostAddEnv = field("Operator token env var (optional for ssh://)", "ATMAN_BUILD_TOKEN");
  const hostSaveButton = element("button", "primary", "Add Host");
  hostSaveButton.type = "submit";
  let editingHost: { alias: string; endpoint: string; token_env: string } | undefined;
  let confirmingRemove: string | undefined;
  const hostCancelEditButton = button("Cancel edit", "Cancel editing Host", () => resetHostEditor());
  hostCancelEditButton.hidden = true;
  const hostFormActions = element("div", "dialog-actions");
  hostFormActions.append(hostSaveButton, hostCancelEditButton);
  function resetHostEditor(): void {
    editingHost = undefined;
    confirmingRemove = undefined;
    hostAddAlias.input.value = "";
    hostAddAlias.input.readOnly = false;
    hostAddEndpoint.input.value = "";
    hostAddEnv.input.value = "";
    hostSaveButton.textContent = "Add Host";
    hostCancelEditButton.hidden = true;
  }
  hostDialog.node.addEventListener("close", () => {
    resetHostEditor();
    hostSshSection.replaceChildren();
  });
  hostDialog.form.append(
    element("p", "dialog-copy", "Switch between this host and remote Hosts from hosts.toml. Remote tokens stay on the local daemon."),
    hostList,
    hostScanSshButton,
    hostSshSection,
    hostAddAlias.label,
    hostAddEndpoint.label,
    hostAddEnv.label,
    hostDialog.error,
    hostFormActions,
  );

  async function renderSshScanList(): Promise<void> {
    const token = originalCredential ?? saved("token");
    if (!token) return;
    const hostBase = new URL("./", location.href).href;
    const catalogApi = hostCatalogApi(token, hostBase, () => {
      if (api !== undefined) disconnect("The connection credential has expired or is invalid.");
    });
    hostScanSshButton.disabled = true;
    hostDialog.error.textContent = "";
    hostSshSection.replaceChildren(element("p", "dialog-copy", "Scanning ~/.ssh/config…"));
    try {
      const scanned = await catalogApi.scanSsh();
      if (!scanned.length) {
        hostSshSection.replaceChildren(element("p", "dialog-copy", "No concrete SSH hosts found in ~/.ssh/config."));
        return;
      }
      const listContainer = element("div", "host-catalog-list");
      const paintRows = (query: string) => {
        const needle = query.trim().toLowerCase();
        const filtered = needle
          ? scanned.filter((entry) =>
              entry.alias.toLowerCase().includes(needle)
              || (entry.hostname?.toLowerCase().includes(needle) ?? false)
              || (entry.user?.toLowerCase().includes(needle) ?? false)
              || (entry.proxy_jump?.toLowerCase().includes(needle) ?? false)
              || entry.source.toLowerCase().includes(needle))
          : scanned;
        if (!filtered.length) {
          listContainer.replaceChildren(element("p", "dialog-copy", "No matching SSH hosts."));
          return;
        }
        const rows = filtered.map((entry) => {
          const row = element("div", "setting-row");
          const hostLabel = entry.hostname ?? entry.alias;
          const target = `${entry.user ? `${entry.user}@` : ""}${hostLabel}${entry.port && entry.port !== 22 ? `:${entry.port}` : ""}${entry.proxy_jump ? ` via ${entry.proxy_jump}` : ""}`;
          const meta = element("div", "");
          meta.append(
            element("strong", "", entry.alias),
            element("p", "dialog-copy", `${target} · ${entry.source}`),
          );
          const actions = element("div", "dialog-actions");
          const imported = entry.registered_as !== undefined;
          const importBtn = button(
            imported ? `Imported (${entry.registered_as})` : "Import",
            `Import ${entry.alias}`,
            () => {
              importBtn.disabled = true;
              void catalogApi.save({
                alias: entry.suggested_alias,
                endpoint: entry.endpoint,
                token_env: "",
              }).then(() => {
                void renderHostDialog();
                void renderSshScanList();
              }).catch((err: unknown) => {
                hostDialog.error.textContent = message(err);
                importBtn.disabled = false;
              });
            },
            imported ? "" : "primary",
          );
          importBtn.disabled = imported;
          actions.append(importBtn);
          row.append(meta, actions);
          return row;
        });
        listContainer.replaceChildren(...rows);
      };
      if (scanned.length > 5) {
        const filterInput = element("input", "");
        filterInput.type = "search";
        filterInput.placeholder = "Filter SSH hosts…";
        filterInput.setAttribute("aria-label", "Filter SSH hosts");
        filterInput.addEventListener("input", () => paintRows(filterInput.value));
        hostSshSection.replaceChildren(filterInput, listContainer);
      } else {
        hostSshSection.replaceChildren(listContainer);
      }
      paintRows("");
    } catch (error) {
      hostSshSection.replaceChildren();
      hostDialog.error.textContent = message(error);
    } finally {
      hostScanSshButton.disabled = false;
    }
  }

  function switchHost(nextHost: string): void {
    const token = originalCredential ?? saved("token");
    if (!token) return;
    if (activeHost === nextHost && api !== undefined) {
      hostDialog.node.close();
      return;
    }
    hostDialog.node.close();
    teardownConnection({ clearSession: true, clearToken: false });
    activeHost = nextHost;
    remember("host", nextHost === "local" ? undefined : nextHost);
    syncHostBadge();
    void connect(token);
  }

  async function renderHostDialog(initialWarning = ""): Promise<void> {
    const token = originalCredential ?? saved("token");
    if (!token) return;
    const hostBase = new URL("./", location.href).href;
    const catalogApi = hostCatalogApi(token, hostBase, () => {
      if (api !== undefined) disconnect("The connection credential has expired or is invalid.");
    });
    hostDialog.error.textContent = initialWarning;
    hostList.replaceChildren(element("p", "dialog-copy", "Loading hosts.toml…"));
    try {
      const snapshot = await catalogApi.list();
      const rows: HTMLElement[] = [];
      const addRow = (alias: string, detail: string, statusText: string, remoteEntry?: typeof snapshot.hosts[number]) => {
        const row = element("div", "setting-row");
        const meta = element("div", "");
        meta.append(
          element("strong", "", `${alias}${alias === activeHost ? " (active)" : ""}`),
          element("p", "dialog-copy", `${detail}${statusText ? ` · ${statusText}` : ""}`),
        );
        const actions = element("div", "dialog-actions");
        const useBtn = button(alias === activeHost ? "Active" : "Connect", `Switch to ${alias}`, () => switchHost(alias), alias === activeHost ? "" : "primary");
        useBtn.disabled = alias === activeHost;
        actions.append(useBtn);
        if (remoteEntry) {
          const testResult = element("span", "dialog-copy", "");
          const testBtn = button("Test", `Test ${alias}`, () => {
            testBtn.disabled = true;
            testResult.textContent = "Testing…";
            void catalogApi.test(alias).then((res) => {
              testResult.textContent = res.ok
                ? `OK (${res.latency_ms}ms, ${res.sessions ?? 0} sessions)`
                : `Failed: ${res.error ?? "unknown error"}`;
            }).catch((err: unknown) => {
              testResult.textContent = `Failed: ${message(err)}`;
            }).finally(() => { testBtn.disabled = false; });
          });
          const editBtn = button("Edit", `Edit ${alias}`, () => {
            confirmingRemove = undefined;
            editingHost = {
              alias: remoteEntry.alias,
              endpoint: remoteEntry.endpoint,
              token_env: remoteEntry.token_env,
            };
            hostAddAlias.input.value = remoteEntry.alias;
            hostAddAlias.input.readOnly = true;
            hostAddEndpoint.input.value = remoteEntry.endpoint;
            hostAddEnv.input.value = remoteEntry.token_env;
            hostSaveButton.textContent = "Update Host";
            hostCancelEditButton.hidden = false;
            hostDialog.error.textContent = "";
            hostAddEndpoint.input.focus();
          });
          if (confirmingRemove === alias) {
            const confirmBtn = button("Confirm remove", `Confirm remove ${alias}`, () => {
              confirmingRemove = undefined;
              confirmBtn.disabled = true;
              void catalogApi.remove(alias).then(() => {
                if (editingHost?.alias === alias) resetHostEditor();
                if (activeHost === alias) switchHost("local");
                else void renderHostDialog();
              }).catch((err: unknown) => {
                hostDialog.error.textContent = message(err);
                confirmBtn.disabled = false;
              });
            }, "danger");
            const cancelBtn = button("Cancel", `Cancel remove ${alias}`, () => {
              confirmingRemove = undefined;
              void renderHostDialog();
            });
            actions.append(editBtn, testBtn, confirmBtn, cancelBtn);
          } else {
            const removeBtn = button("Remove", `Remove ${alias}`, () => {
              confirmingRemove = alias;
              void renderHostDialog();
            });
            actions.append(editBtn, testBtn, removeBtn);
          }
          meta.append(testResult);
        }
        row.append(meta, actions);
        rows.push(row);
      };
      addRow("local", location.host, "This daemon");
      for (const entry of snapshot.hosts) {
        const isSsh = entry.endpoint.startsWith("ssh://");
        const detail = entry.token_env ? `${entry.endpoint} · $${entry.token_env}` : entry.endpoint;
        const statusText = isSsh && !entry.token_env
          ? "SSH auto-tunnel · auto token"
          : `${isSsh ? "SSH auto-tunnel · " : ""}${entry.token_present ? "token set" : "token NOT set on daemon"}`;
        addRow(entry.alias, detail, statusText, entry);
      }
      for (const [alias, err] of Object.entries(snapshot.errors)) {
        const row = element("p", "dialog-error", `${alias}: ${err}`);
        rows.push(row);
      }
      hostList.replaceChildren(...rows);
    } catch (error) {
      hostList.replaceChildren();
      hostDialog.error.textContent = message(error);
    }
  }

  hostDialog.form.addEventListener("submit", (event) => {
    event.preventDefault();
    const token = originalCredential ?? saved("token");
    if (!token) return;
    const alias = hostAddAlias.input.value.trim();
    const endpoint = hostAddEndpoint.input.value.trim();
    const token_env = hostAddEnv.input.value.trim();
    const isSsh = endpoint.startsWith("ssh://");
    if (!alias || !endpoint || (!isSsh && !token_env)) {
      hostDialog.error.textContent = isSsh
        ? "Fill in alias and ssh:// endpoint."
        : "Fill in alias, endpoint, and token env var.";
      return;
    }
    hostSaveButton.disabled = true;
    hostDialog.error.textContent = "";
    const hostBase = new URL("./", location.href).href;
    const catalogApi = hostCatalogApi(token, hostBase, () => {
      if (api !== undefined) disconnect("The connection credential has expired or is invalid.");
    });
    const expected = editingHost;
    void catalogApi.save({ alias, endpoint, token_env }, expected).then((snapshot) => {
      resetHostEditor();
      const savedEntry = snapshot.hosts.find((item) => item.alias === alias);
      const warning = savedEntry && token_env && !savedEntry.token_present
        ? `Saved ${alias}, but ${token_env} is not set on the local daemon — export it and restart the daemon to connect.`
        : "";
      void renderHostDialog(warning);
    }).catch((err: unknown) => {
      hostDialog.error.textContent = message(err);
    }).finally(() => { hostSaveButton.disabled = false; });
  });

  hostButton?.addEventListener("click", () => {
    if (!hostDialog.node.open) hostDialog.node.showModal();
    void renderHostDialog();
  }, listener);

  let disconnectArmTimer: ReturnType<typeof setTimeout> | undefined;
  const resetDisconnectArm = () => {
    clearTimeout(disconnectArmTimer);
    disconnectArmTimer = undefined;
    delete disconnectButton.dataset.armed;
    disconnectButton.setAttribute("aria-label", "Disconnect");
    disconnectButton.title = "Disconnect";
  };
  lifetime.signal.addEventListener("abort", () => clearTimeout(disconnectArmTimer), { once: true });
  disconnectButton.addEventListener("blur", resetDisconnectArm, listener);
  disconnectButton.addEventListener("click", () => {
    if (disconnectButton.dataset.armed === "true") {
      resetDisconnectArm();
      disconnect();
      return;
    }
    disconnectButton.dataset.armed = "true";
    disconnectButton.setAttribute("aria-label", "Confirm disconnect");
    disconnectButton.title = "Click again to disconnect";
    setStatus("Click Disconnect again to disconnect.");
    disconnectArmTimer = setTimeout(resetDisconnectArm, 4000);
  }, listener);
  devicesButton.addEventListener("click", () => {
    if (!api || !originalCredential || !connectionRead) return;
    const read = activeWindow === undefined ? undefined : windowReads.get(activeWindow);
    const view = openingSession ? undefined : activeWindow === undefined
      ? selected : read && activityTargets.get(read)?.view;
    const session = view && { id: view.session_id, label: view.title || view.session_id.slice(0, 8) };
    deviceManager.open(
      deviceAdmin(originalCredential, new URL("./", location.href).href, () => {
        if (api !== undefined) disconnect("The connection credential has expired or is invalid.");
      }),
      session,
      connectionRead.signal,
    );
  }, listener);
  function openSettings(focusCoAuthor: boolean) {
    if (settings.node.open) return;
    appearanceChoices.replaceChildren(...(["system", "dark", "light"] as const satisfies readonly ThemeChoice[]).map((choice) => {
      const node = button(choice, `Theme: ${choice}`, () => {
        chooseTheme(choice);
        for (const item of appearanceChoices.querySelectorAll<HTMLButtonElement>("button")) {
          item.setAttribute("aria-pressed", String(item.dataset.theme === choice));
        }
      }, "tab");
      node.dataset.theme = choice;
      node.setAttribute("aria-pressed", String(choice === currentChoice()));
      return node;
    }));
    settingsLinks.replaceChildren();
    for (const command of collectCommands(shell)) {
      if (!["providers", "models", "aliases", "mcp", "media", "storage", "formula", "prompt-suggestion", "mode-theme"].includes(command.id)) continue;
      settingsLinks.append(button(command.label, command.label, () => {
        settings.node.close();
        if (usable(shell, command.control)) command.control.click();
      }));
    }
    workbenchLinks.replaceChildren();
    const paletteControl = shell.querySelector<HTMLButtonElement>(".palette-toggle");
    if (paletteControl && !paletteControl.disabled) {
      workbenchLinks.append(button("Command palette (Ctrl P)", "Command palette", () => {
        settings.node.close();
        paletteControl.click();
      }));
    }
    if (hostButton && !hostButton.hidden) {
      workbenchLinks.append(button(`Switch host (@${activeHost})`, "Switch Host", () => {
        settings.node.close();
        hostButton.click();
      }));
    }
    if (!devicesButton.hidden) {
      workbenchLinks.append(button("Paired devices", "Devices", () => {
        settings.node.close();
        devicesButton.click();
      }));
    }
    if (!disconnectButton.hidden) {
      let armed = false;
      const leaveButton = button("Disconnect host", "Disconnect", () => {
        if (!armed) {
          armed = true;
          leaveButton.textContent = "Confirm disconnect";
          leaveButton.classList.add("danger");
          return;
        }
        settings.node.close();
        disconnect();
      });
      workbenchLinks.append(leaveButton);
    }
    coAuthorRow.hidden = coAuthorStatus.hidden = !coAuthorSupported;
    refreshSettings.hidden = true;
    settings.node.showModal();
    coAuthorFocusFrom = focusCoAuthor ? document.activeElement : null;
    if (coAuthorSupported) void loadCoAuthor();
  }
  settingsButton.addEventListener("click", () => openSettings(false), listener);
  settings.form.addEventListener("submit", (event) => event.preventDefault(), listener);
  newProjectButton.addEventListener("click", () => {
    workspacePicker.show(newProjectButton, activeHost);
  }, listener);
  allProjectsButton?.addEventListener("click", () => {
    openProjectsHub?.();
  }, listener);
  indexedHistoryButton.addEventListener("click",()=>{if(api && connectionRead)historicalSessions.show(api,connectionRead.signal);},listener);
  refreshButton.addEventListener("click", () => { refreshDirectory(); syncOrigin(originSelection?.session, true); }, listener);
  shell.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.isComposing || document.querySelector("dialog[open]")) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
      event.preventDefault();
      focusProjectSearch();
    }
  }, listener);

  const savedToken = saved("token");
  syncHostBadge();
  if (savedToken === undefined) {
    disconnectButton.hidden = true;
    refreshButton.hidden = true;
    if (hostButton) hostButton.hidden = true;
    renderDisconnected();
    auth.node.showModal();
  } else {
    void connect(savedToken);
  }

  return () => {
    clearLanding();
    pendingInitialPrompts.clear();
    delete shell.dataset.operator;
    hostSettingsTarget = undefined;
    presentHostSettings?.(undefined, false);
    connectionRevision++;
    retireProjectPreviews();
    projectDirectory.close();
    overviewSupported = false;
    overview.select(undefined);
    activitySupported = false;
    terminalsSupported = false;
    presentTerminals(undefined);
    activity.disconnect();
    approvalsSupported = false;
    approvals.disconnect();
    interactions.disconnect();
    revision++;
    api = undefined;
    lifetime.abort();
    listingRead?.abort();
    projectRead?.abort();
    connectionRead?.abort();
    settingsRequest?.abort();
    closeConversation();
    windows.destroy();
    input.destroy();
    fork.unbind(false);
    void unmount(fork);
    newSessionCommand.remove(); sessionSearch.remove(); projectSearch.remove();
    deleteSessionCommand.remove(); deleteOriginalCommand.remove(); deleteGuide.remove(); coAuthorCommand.remove();
    for (const control of sessionEditCommands) control.remove();
    void unmount(sessionEditor); void unmount(historicalSessions);
    void unmount(workspacePicker);
    void unmount(deviceManager);
    historyUI.destroy();
    views.clear();
    auth.node.remove();
    createDialog.remove();
    settings.node.remove();
    hostDialog.node.remove();
  };
}

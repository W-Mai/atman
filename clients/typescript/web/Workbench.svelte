<script lang="ts">
  import { onMount, tick } from "svelte";
  import { connectionTone, mediaPanelDocked, mediaPanelTabs, mediaRailDrawer } from "./shell-layout.ts";
  import { goalLine as goalLineText } from "./goal-line.ts";
  import { installDialogFocus } from "./dialog-focus.ts";
  import FormulaSettings from "./FormulaSettings.svelte";
  import PromptSuggestionSettings from "./PromptSuggestionSettings.svelte";
  import CommandMenu from "./CommandMenu.svelte";
  import { usable, type CommandId } from "./command-menu.ts";
  import FlowHub, { type FlowHubConnection } from "./FlowHub.svelte";
  import type { FlowMapView } from "./flow-map.ts";
  import OverviewPanel from "./OverviewPanel.svelte";
  import InteractionPanel from "./InteractionPanel.svelte";
  import type { InteractionView } from "./interaction-activity.ts";
  import type { OverviewView } from "./flow-overview.ts";
  import FocusRail from "./FocusRail.svelte";
  import ExecutionPanel from "./ExecutionPanel.svelte";
  import ApprovalActivity from "./ApprovalActivity.svelte";
  import ApprovalReview from "./ApprovalReview.svelte";
  import ApprovalReceipt from "./ApprovalReceipt.svelte";
  import { decisionFeedback, fieldOwnsEscape, queueItems } from "./approval-review.ts";
  import { escapeAction } from "./escape-action.ts";
  import TerminalPanel from "./TerminalPanel.svelte";
  import type { FlowClient } from "../src/index.ts";
  import WorkUsage from "./WorkUsage.svelte";
  import WorkLog from "./WorkLog.svelte";
  import type { UsageObservation } from "./work-usage.ts";
  import type { LogObservation } from "./work-log.ts";
  import type { ApprovalAction, ApprovalSelection } from "../src/approvals.ts";
  import type { ApprovalView } from "./approval-activity.ts";
  import type { ActivityView, ExecutionAction } from "./execution-activity.ts";
  import type { WorkbenchElements } from "./shell-elements.ts";
  import HostSettingsWindow from "./HostSettingsWindow.svelte";
  import type { HostSettingsTarget } from "./host-settings.ts";
  import { chooseTheme, nextChoice, observeTheme, type ThemeChoice } from "./theme.ts";

  let { onReady }: { onReady: (elements: WorkbenchElements) => void | (() => void) } = $props();
  const searchShortcut = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘K" : "Ctrl L";
  let menu: CommandMenu;
  let shell: HTMLElement = $state()!;
  let sidebarToggle!: HTMLButtonElement;
  let connectionState!: HTMLElement;
  let sidebar!: HTMLElement;
  let sessions!: HTMLElement;
  let search!: HTMLInputElement;
  let sessionTitle = $state("No Session selected");
  let projectRoot = $state("");
  let projectName = $derived(projectRoot.split(/[/\\]/).filter(Boolean).at(-1) || projectRoot);
  let tabs!: HTMLElement;
  let content!: HTMLElement;
  let composer!: HTMLElement;
  let status!: HTMLElement;
  let hostButton!: HTMLButtonElement;
  let disconnectButton!: HTMLButtonElement;
  let settingsButton!: HTMLButtonElement;
  let devicesButton!: HTMLButtonElement;
  let indexedHistoryButton!:HTMLButtonElement;
  let forkStatusButton!: HTMLButtonElement;
  let allProjectsButton!: HTMLButtonElement;
  let newProjectButton!: HTMLButtonElement;
  let refreshButton!: HTMLButtonElement;
  let themeChoice = $state<ThemeChoice>("system");
  let connectionBadge = $state<{ tone: string; mark: string; label: string }>({ tone: "bad", mark: "[ ]", label: "Disconnected" });
  $effect(() => observeTheme((choice) => { themeChoice = choice; }));
  let focusRail: FocusRail | undefined = $state();
  let overview = $state.raw<OverviewView | undefined>();
  // One line of the goal for the header; empty until the Overview has read it.
  let goalLine = $derived(goalLineText(overview?.snapshot?.goal?.objective.text));
  let overviewActions: Parameters<WorkbenchElements["bindOverviewActions"]>[0] | undefined;
  function showOverview(visible: boolean) { overviewActions?.visible(visible); }
  function refreshOverview() { overviewActions?.refresh(); }
  let activity = $state.raw<ActivityView | undefined>();
  let usage = $state.raw<UsageObservation | undefined>();
  let terminalFlow = $state.raw<FlowClient>();
  let terminalStop = $state(false);
  let terminalPanel = $state<TerminalPanel>();
  let logs = $state.raw<LogObservation | undefined>();
  let approvals = $state.raw<ApprovalView | undefined>();
  let approvalAttention = $derived(Boolean(approvals?.attention || (approvals?.pending && !approvals.sending && !approvals.checking)));
  let interactions = $state.raw<InteractionView | undefined>();
  let interactionActions: Parameters<WorkbenchElements["bindInteractionActions"]>[0] | undefined;
  function startCompact(view: InteractionView, trigger: HTMLButtonElement) {
    if (!view.manual?.available || interactions !== view) return;
    void interactionActions?.startCompact?.(view);
    void focusRail?.openActivity(trigger);
  }
  let approvalActions: Parameters<WorkbenchElements["bindApprovalActions"]>[0] | undefined;
  function reviewApproval(view: ApprovalView, selection: ApprovalSelection) {
    return approvalActions?.review(view, selection) ?? false;
  }
  function dismissApproval(view: ApprovalView) { approvalActions?.dismiss(view); }
  function issueApproval(view: ApprovalView, action: ApprovalAction) { approvalActions?.issue(view, action); }
  /**
   * Esc in the review: deny what was queued, then stop the current turn, as the terminal does. The stop is
   * asked for even when a denial failed; the notice says what happened, and when the turn cannot be stopped here.
   */
  function escapeApproval(view: ApprovalView) {
    void approvalActions?.denyAll(view, () => {
      const current = activity;
      if (!current?.canControl || !current.observed?.allowed_actions.includes("cancel_turn")) return false;
      issue(current, "cancel_turn");
      return true;
    });
  }
  function checkApproval(view: ApprovalView) { approvalActions?.check(view); }
  function dismissPendingApproval(view: ApprovalView) { approvalActions?.dismissPending(view); }
  function refreshApprovals() { approvalActions?.refresh(); }
  let activityActions: Parameters<WorkbenchElements["bindActivityActions"]>[0] | undefined;

  function refreshActivity() { activityActions?.refresh(); }
  function issue(view: ActivityView, action: ExecutionAction) { activityActions?.issue(view, action); }
  function retry(view: ActivityView) { activityActions?.retry(view); }
  let overviewOpen = $state(false);
  let projectsDrawer = $state(false);
  let compactFocus = $state(false);
  let desktopOverview = matchMedia(mediaPanelDocked).matches;
  let hostSettings = $state.raw<HostSettingsTarget | undefined>();
  let hasFlowPanels = $state(false);
  let map = $state.raw<FlowMapView | undefined>();
  let hubConnection = $state.raw<FlowHubConnection>();
  let hub: FlowHub | undefined = $state();
  let mapOpen = $state(false);
  let flowCommandsUsable = $derived(hasFlowPanels && !mapOpen && !projectsDrawer && !(overviewOpen && compactFocus));
  let mapBlocked = $state(false);
  let mapToggle = $state<HTMLButtonElement>();

  async function toggleFlowMap() {
    mapOpen = !mapOpen;
    if (!mapOpen) return;
    map?.refresh();
    await tick();
    if (mapOpen) await hub?.focus();
  }

  function presentFlowMap(view: FlowMapView | undefined) {
    if (view && !map && !compactFocus) overviewOpen = desktopOverview;
    map = view;
    if (!view) { if (!hubConnection) mapOpen = false; overviewOpen = false; }
  }


  onMount(() => {
    const stopDialogFocus = installDialogFocus();
    window.addEventListener("keydown", commandKeys, true);
    shell.addEventListener("atman-command", localCommand as EventListener);
    const cleanup = onReady({
      shell, sidebarToggle, connectionState, sidebar, sessions, search,
      showSessionTitle: (title, project) => { sessionTitle = title; projectRoot = project || ""; },
      tabs, content, composer, status, hostButton, disconnectButton, settingsButton, devicesButton, indexedHistoryButton, forkStatusButton, allProjectsButton, newProjectButton, refreshButton,
      openProjectsHub: () => {
        if (projectsDrawer) closeProjects();
        mapOpen = true;
        void hub?.openTab("sessions");
      },
      showConversationTarget: returnToConversation,
      presentFlowMap,
      presentFlowHub: (connection) => { hubConnection = connection; if (!connection) mapOpen = false; },
      presentHostSettings: (target, flowOpen = false) => { hostSettings = target; hasFlowPanels = flowOpen; },
      presentOverview: (view) => { overview = view; },
      bindOverviewActions: (actions) => { overviewActions = actions; },
      presentTerminals: (flow, stop = false) => { terminalFlow = flow; terminalStop = stop; },
      presentActivity: (view) => { activity = view; },
      presentUsage: (observation) => { usage = observation; },
      presentLogs: (observation) => { logs = observation; },
      bindActivityActions: (actions) => { activityActions = actions; },
      openApprovals: (view, trigger) => {
        if (approvals !== view || !view.attention) return;
        // A hidden review comes back above the composer; with one already shown, the queue is in Activity.
        const first = queueItems(view.snapshot)[0];
        if (!view.review && first && approvalActions?.review(view, first)) return;
        void focusRail?.openActivity(trigger);
      },
      openApprovalQueue: async (view) => {
        await tick();
        if (approvals?.key === view.key) await focusRail?.openActivity();
      },
      presentApprovals: (view) => { approvals = view; },
      bindApprovalActions: (actions) => { approvalActions = actions; },
      presentInteractions: (view) => { interactions = view; },
      bindInteractionActions: (actions) => { interactionActions = actions; },
    });
    const projectsMedia = matchMedia(mediaRailDrawer);
    const focusMedia = matchMedia(mediaPanelTabs);
    function syncLayout() {
      const wasDrawer = projectsDrawer;
      projectsDrawer = projectsMedia.matches && shell.classList.contains("sidebar-open");
      if (compactFocus !== focusMedia.matches) {
        compactFocus = focusMedia.matches;
        overviewOpen = !compactFocus && !!map && desktopOverview;
      }
      mapBlocked = tabs.inert;
      if (projectsDrawer) overviewOpen = false;
      if (projectsDrawer && !wasDrawer) void tick().then(() => {
        if (projectsDrawer && !document.querySelector("dialog[open]") && document.activeElement !== search)
          (sidebar.querySelector<HTMLElement>('.session-row[aria-current="true"]') ?? sidebar).focus({ preventScroll: true });
      });
    }
    const paintTone = () => {
      const label = (connectionState.textContent ?? "").trim();
      const { tone: next, mark } = connectionTone(label);
      if (connectionState.dataset.tone !== next) connectionState.dataset.tone = next;
      if (connectionState.dataset.mark !== mark) connectionState.dataset.mark = mark;
      if (label) connectionState.setAttribute("aria-label", label);
      connectionBadge = { tone: next, mark, label: label || "Disconnected" };
    };
    const tone = new MutationObserver(paintTone);
    paintTone();
    tone.observe(connectionState, { childList: true, characterData: true, subtree: true });
    const observer = new MutationObserver(syncLayout);
    observer.observe(sidebarToggle, { attributeFilter: ["aria-expanded"] });
    observer.observe(tabs, { attributeFilter: ["inert"] });
    async function returnToConversation(target: HTMLElement) {
      const origin = document.activeElement;
      mapOpen = false;
      if (compactFocus && overviewOpen) await focusRail?.close();

      await tick();
      if ((compactFocus && overviewOpen) || projectsDrawer || !target.isConnected || target.closest("[inert]")) return;
      if (document.activeElement !== origin && document.activeElement !== document.body && document.activeElement !== target) return;
      target.focus({ preventScroll: true });
    }
    projectsMedia.addEventListener("change", syncLayout);
    focusMedia.addEventListener("change", syncLayout);
    syncLayout();
    // Panel windows float over the conversation but end above the composer and the approval review.
    const panelBottom = () => shell.style.setProperty("--panel-bottom", Math.max(0, innerHeight - content.getBoundingClientRect().bottom) + "px");
    const panelObserver = new ResizeObserver(panelBottom);
    panelObserver.observe(content);
    panelBottom();
    return () => {
      stopDialogFocus();
      panelObserver.disconnect();
      observer.disconnect();
      tone.disconnect();
      projectsMedia.removeEventListener("change", syncLayout);
      focusMedia.removeEventListener("change", syncLayout);
      window.removeEventListener("keydown", commandKeys, true);
      shell.removeEventListener("atman-command", localCommand as EventListener);
      cleanup?.();
    };
  });

  function revealDesktopProjects() {
    sidebarToggle.click();
    (search.hidden ? sidebar : search).focus({ preventScroll: true });
  }

  function commandKeys(event: KeyboardEvent) {
    if (!shell || event.defaultPrevented || event.isComposing || event.keyCode === 229 || event.altKey || event.metaKey ||
        document.querySelector("dialog[open]:not(.panel-window)")) return;
    const key = event.key.toLowerCase();
    if (key === "f1" || (event.ctrlKey && !event.shiftKey && key === "p")) {
      event.preventDefault(); if (!event.repeat) void menu.open(key === "f1"); return;
    }
    if (!event.ctrlKey) return;
    if (key === "x" && !event.shiftKey && event.target instanceof HTMLTextAreaElement && composer.contains(event.target) &&
        event.target.selectionStart === event.target.selectionEnd) {
      const question = shell.querySelector<HTMLButtonElement>('.flow-window.active button[data-command="question stop"][data-stoppable="true"]');
      if (question && usable(shell, question)) { event.preventDefault(); if (!event.repeat) question.click(); }
      else if (!event.repeat && menu.activate("cancel")) event.preventDefault();
      return;
    }
    const id = key === "]" || (key === "a" && event.shiftKey) ? "activity" : event.shiftKey ? undefined
      : key === "k" ? "history" : key === "y" ? "goal" : key === "l" ? "projects" : undefined;
    if (id && !event.repeat && menu.activate(id)) event.preventDefault();
  }

  function localCommand(event: CustomEvent<{ id: CommandId }>) {
    if (document.querySelector("dialog[open]:not(.panel-window)")) return;
    if (menu.activate(event.detail.id)) event.preventDefault();
  }

  function projectsOpen() {
    return projectsDrawer;
  }

  function closeProjects() {
    if (!projectsOpen()) return;
    sidebarToggle.click();
    sidebarToggle.focus();
  }

  function setFocusPanelOpen(open: boolean) {
    if (open && projectsOpen()) closeProjects();
    if (!compactFocus) desktopOverview = open;
    overviewOpen = open;
  }

  function handleEscape(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || document.querySelector("dialog[open]")) return;
    if (projectsDrawer && event.key === "Tab") {
      const choices = [sidebarToggle, ...sidebar.querySelectorAll<HTMLElement>("button:enabled, input:enabled, select:enabled, summary")]
        .filter(node => node.getClientRects().length > 0);
      const end = choices.at(-1);
      if (event.shiftKey && document.activeElement === sidebarToggle) { event.preventDefault(); end?.focus(); }
      else if (!event.shiftKey && document.activeElement === end) { event.preventDefault(); sidebarToggle.focus(); }
      return;
    }
    if (event.key !== "Escape") return;
    // The order of the table (and its terminal basis) is in escape-action.ts.
    const target = event.target instanceof Element ? event.target : null;
    const action = escapeAction({
      reviewOwnsKey: Boolean(approvals?.review && approvals.canDecide),
      ownField: fieldOwnsEscape(target),
      projectsOpen: projectsOpen(),
      mapOpen,
      inHub: Boolean(target?.closest("#flow-map-workspace")),
      compact: compactFocus,
      overviewOpen,
      canCancel: Boolean(activity?.canControl && activity.observed?.allowed_actions.includes("cancel_turn")),
      inRail: Boolean(target?.closest(".focus-rail")),
    });
    if (action === "pass") return;
    if (action === "close-projects") closeProjects();
    else if (action === "close-map") { mapOpen = false; mapToggle?.focus(); }
    else if (action === "cancel-turn" && activity) issue(activity, "cancel_turn");
    else void focusRail?.close(true);
    event.preventDefault();
  }
</script>

<svelte:window onkeydown={handleEscape} />

<div class="shell" class:overview-open={overviewOpen} bind:this={shell}>
  {#if terminalFlow}
    {#key terminalFlow}
      <button type="button" class="command-action" data-command="terminals" onclick={() => terminalPanel?.open()}>Terminals</button>
      <TerminalPanel bind:this={terminalPanel} flow={terminalFlow} canStop={terminalStop} />
    {/key}
  {/if}
  {#if activity?.canControl}
    {#key activity.key + "/" + activity.observed?.revision}
    {#each activity.observed?.allowed_actions ?? [] as action (action)}
      {#if action === "cancel_turn" || action === "recover"}
        <button class="command-action" data-command={action === "cancel_turn" ? "cancel" : "recover"}
          onclick={() => activity && issue(activity, action)}>{action === "cancel_turn" ? "Stop current turn" : "Recover interrupted turn"}</button>
      {/if}
    {/each}
    {/key}
  {/if}
  <header class="topbar">
    <div class="brand">
      <button bind:this={sidebarToggle} data-command="project-sidebar" type="button" class="icon sidebar-toggle" aria-controls="session-sidebar" aria-expanded="true" aria-label="Projects" title="Projects">
        ≡
      </button>
      <span class="brand-chip">∴ <span class="brand-word">atman</span></span>
    </div>
    <div class="target-path">
      {#if projectName}<span class="target-project" title={projectRoot}>{projectName}</span><span class="path-separator" aria-hidden="true">/</span>{/if}
      <h1 class="target-title" title={sessionTitle}>{sessionTitle}</h1>
      <span class="header-goal" title={goalLine}>{goalLine}</span>
    </div>
    <div class="connection" inert={projectsDrawer}>
      <button type="button" class="icon palette-toggle" aria-label="Command palette" title="Command palette (Ctrl P)" onclick={() => menu.open()}>⌘</button>
      <button type="button" class="theme-switch" aria-label={"Theme: " + themeChoice + ". Activate to change."} title={"Theme: " + themeChoice}
        onclick={() => chooseTheme(nextChoice(themeChoice))}><span aria-hidden="true">◐</span><span class="theme-word">{themeChoice}</span></button>
      <FormulaSettings/>
      <PromptSuggestionSettings/>
      <button type="button" class="command-action" data-command="keybindings" onclick={() => menu.open(true)}>Keybindings</button>
      {#if interactions?.manual && !mapOpen}
        <button type="button" class="command-action" data-command="compact" disabled={!interactions.manual.available}
          onclick={e => interactions && startCompact(interactions, e.currentTarget)}>Compact context</button>
      {/if}
      {#if map || hubConnection}
        <button bind:this={mapToggle} data-command="flows" type="button" class="icon labeled map-toggle" aria-pressed={mapOpen}
          aria-controls="flow-map-workspace" aria-label={mapOpen ? "Show Transcript" : "Show Flow Hub"}
          title={mapOpen ? "Show Transcript" : "Show Flow Hub"}
          inert={projectsDrawer || (overviewOpen && compactFocus)} onclick={toggleFlowMap}>
          <svg viewBox="0 0 18 18" aria-hidden="true">
            {#if mapOpen}<path d="M4 5h10M4 9h10M4 13h7" />
            {:else}<path d="M5 4H3v9h2m0-4H3m4-5h7M7 9h7m-7 4h7" />{/if}
          </svg><span class="top-label">{mapOpen ? "transcript" : "flows"}</span>
        </button>
      {/if}
      <button bind:this={hostButton} data-command="hosts" type="button" class="theme-switch host-switch" aria-label="Switch Host" title="Switch Host (hosts.toml)" aria-haspopup="dialog" hidden>@local ▾</button>
      <span bind:this={connectionState} class="connection-state">Disconnected</span>
      <span class="connection-badge" data-tone={connectionBadge.tone} title={connectionBadge.label} aria-hidden="true">{connectionBadge.mark}</span>
      <button bind:this={forkStatusButton} type="button" class="icon workspace-pending" aria-label="Resume Session Fork"
        title="Resume Session Fork" aria-haspopup="dialog" hidden inert={projectsDrawer || (overviewOpen && compactFocus)}>⑂</button>
      <button bind:this={settingsButton} data-command="settings" type="button" class="icon labeled settings-toggle" aria-label="Settings" title="Settings"
        aria-haspopup="dialog" hidden inert={projectsDrawer || (overviewOpen && compactFocus)}>
        <svg viewBox="0 0 18 18" aria-hidden="true"><path d="M3 5h12M3 9h12M3 13h12M6 3.5v3M12 7.5v3M8 11.5v3"/></svg><span class="top-label">settings</span>
      </button>
      <button bind:this={disconnectButton} type="button" class="icon disconnect-toggle" aria-label="Disconnect" title="Disconnect">
        <svg viewBox="0 0 18 18" aria-hidden="true"><path d="M8 3.5H3.5v11H8m1-5.5h6m-2.5-2.5L15 9l-2.5 2.5"/></svg>
      </button>
    </div>
  </header>

  <nav bind:this={sidebar} class="sidebar" id="session-sidebar" aria-label="Projects" tabindex="-1">
    <div class="rail-head">
      <h2 class="sidebar-title">Projects</h2>
      <button type="button" class="icon rail-collapse" aria-label="Hide Projects" title="Hide Projects"
        onclick={() => { sidebarToggle.click(); sidebarToggle.focus(); }}>‹</button>
    </div>
    <div class="sidebar-tools">
      <button bind:this={allProjectsButton} data-command="all-projects" type="button" class="icon" aria-label="All projects" title="Browse all projects" data-hint="Browse and pin all projects">≡</button>
      <button bind:this={newProjectButton} data-command="new-project" type="button" class="icon" aria-label="New Project" title="New Project" data-hint="Open a folder as a new project" aria-haspopup="dialog" hidden>+</button>
      <button bind:this={refreshButton} type="button" class="icon" aria-label="Refresh Projects and Sessions" title="Refresh Projects and Sessions" data-hint="Refresh projects and sessions">↻</button>
    </div>
    <div class="project-search">
      <span aria-hidden="true">⌕</span>
      <input bind:this={search} class="session-search" type="search" aria-label="Find project or session" placeholder="Find a session…" />
      <kbd aria-hidden="true">{searchShortcut}</kbd>
    </div>
    <div bind:this={sessions} class="session-list"></div>
    <div class="sidebar-footer">
      <button bind:this={indexedHistoryButton} data-command="indexed-history" type="button" aria-haspopup="dialog" hidden>Indexed history</button>
      <button bind:this={devicesButton} data-command="devices" type="button" aria-haspopup="dialog" hidden>Devices</button>
    </div>
  </nav>

  <div class="projects-reveal">
    <button type="button" class="icon" aria-controls="session-sidebar" aria-expanded="false"
      aria-label="Show Projects" title="Show Projects" onclick={revealDesktopProjects}>P</button>
  </div>

  <main class="workspace" aria-labelledby="workbench-transcript" inert={projectsDrawer || (overviewOpen && compactFocus)}>
    <h2 class="visually-hidden" id="workbench-transcript">Transcript</h2>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (The independent scroll region must support keyboard scrolling.) -->
    <div bind:this={content} class="content" role="region" aria-labelledby="workbench-transcript" tabindex="0" class:map-transcript-hidden={mapOpen} inert={mapOpen}></div>
    <div class="map-workspace" id="flow-map-workspace" hidden={!mapOpen}>
      {#if hubConnection || mapOpen}<FlowHub bind:this={hub} connection={hubConnection} {map} pending={mapBlocked} open={mapOpen} />{/if}
    </div>
    <div class="flow-window-layer" hidden={mapOpen} inert={mapOpen}></div>
    {#if approvals?.review || interactions?.attention || (approvals && decisionFeedback(approvals))}
      <div class="approval-dock">
        {#if approvals?.review}
          {#key approvals.key}<ApprovalReview view={approvals} review={reviewApproval} dismiss={dismissApproval} issue={issueApproval} escape={escapeApproval} />{/key}
        {:else if approvals}
          {#key approvals.key}<ApprovalReceipt view={approvals} check={checkApproval} dismissPending={dismissPendingApproval} />{/key}
        {/if}
        {#if interactions?.attention}
          {#key interactions.key}
            <InteractionPanel wide view={interactions} {startCompact} refresh={() => interactionActions?.refresh()}
              check={(view) => interactionActions?.check(view)} dismissUnknown={(view) => interactionActions?.dismissUnknown(view)}
              issue={(view, id, kind, reply) => interactionActions?.issue(view, id, kind, reply)} />
          {/key}
        {/if}
      </div>
    {/if}
    <div bind:this={status} class="status-line" role="status"></div>
    <div bind:this={composer} class="composer-slot" class:map-hidden={mapOpen} inert={mapOpen}></div>
  </main>

  <button type="button" class="drawer-scrim projects-scrim" aria-label="Close Projects" tabindex="-1" onclick={closeProjects}></button>
  {#snippet overviewFlows()}
    <h3 class="flows-heading">Flows</h3>
    <nav bind:this={tabs} class="flow-tabs" aria-label="Flows"></nav>
  {/snippet}
  {#snippet overviewContent()}
    <OverviewPanel view={overview} refresh={refreshOverview} flows={overviewFlows} />
  {/snippet}
  {#snippet activityContent(visible: boolean)}
    {#if activity}
      {#key activity.key}
        <ExecutionPanel view={activity} refresh={refreshActivity} {issue} {retry} />
      {/key}
    {/if}
    {#if terminalFlow}
      <button type="button" class="terminal-launch" onclick={() => terminalPanel?.open()}>Terminals…</button>
    {/if}
    {#if approvals}
      {#key approvals.key}
        <ApprovalActivity view={approvals} refresh={refreshApprovals} review={reviewApproval}
          check={checkApproval} dismissPending={dismissPendingApproval} />
      {/key}
    {/if}
    {#if interactions && !interactions.attention}
      {#key interactions.key}
        <InteractionPanel view={interactions} {startCompact} refresh={() => interactionActions?.refresh()}
          check={(view) => interactionActions?.check(view)} dismissUnknown={(view) => interactionActions?.dismissUnknown(view)}
          issue={(view, id, kind, reply) => interactionActions?.issue(view, id, kind, reply)} />
      {/key}
    {/if}
    {#if usage}
      {#key usage.key}<WorkUsage observation={usage} {visible} latest />{/key}
    {/if}
    {#if logs}
      {#each logs.targets as target (target.key)}
        <WorkLog {target} read={logs.read} {visible} />
      {/each}
    {/if}
  {/snippet}
  <CommandMenu bind:this={menu} {shell} />
  <HostSettingsWindow target={hostSettings} hasFlowCommands={flowCommandsUsable} />
  <FocusRail bind:this={focusRail} open={overviewOpen} compact={compactFocus} blocked={projectsDrawer} availableTarget={!!(map || overview || activity || terminalFlow)}
    primaryLabel={mapOpen ? "Flow Hub" : "Transcript"} setOpen={setFocusPanelOpen} {overviewContent} {showOverview}
    activity={activity || approvals || interactions || usage || logs || terminalFlow ? {
      capability: "activity.read",
      state: activity?.attention || approvalAttention || interactions?.attention ? "busy"
        : activity?.error || approvals?.failed || interactions?.error ? "unavailable" : "idle",
      responseNeeded: approvalAttention || Boolean(interactions?.attention),
      content: activityContent,
    } : undefined} />
</div>

<style>
  .map-transcript-hidden { visibility: hidden; grid-area: 1 / 1; }
  .map-workspace:not([hidden]) { grid-area: 1 / 1; display: grid; min-block-size: 0; }
  .map-toggle[aria-pressed="true"] { color: var(--accent); }
</style>

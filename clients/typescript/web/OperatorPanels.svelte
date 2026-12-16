<script module lang="ts">
  import type { AtmanClient, Dtos, FlowClient } from "../src/index.ts";
  export type OperatorPanelsTarget = {
    flow: FlowClient;
    history: boolean;
    goals: boolean;
    memory: boolean;
    knowledgeEdit: boolean;
    knowledgeOrganize: boolean;
    mcp: boolean;
    mcpBrowser: boolean;
    mcpConfig: boolean;
    mediaSettings: boolean;
    providers: boolean;
    providerTest: boolean;
    providerAccount: boolean;
    providerLogin: boolean;
    definitions: boolean;
    modelTest: boolean;
    storage: boolean;
    workspace: boolean;
    worktrees: boolean;
    changeWorktree: boolean;
    inboxHistory: boolean;
    links: boolean;
    previews?: { api: AtmanClient; projectRoot: string };
    management?: AtmanClient;
    /** Session and Flow names for pickers and labels; absent when the host cannot list them. */
    directory?: NameSource;
    watchers: boolean;
    cancelWatcher: boolean;
    saveWatcher: boolean;
    timers: boolean;
    cancelTimer: boolean;
    flowAt: (address: Dtos["FlowAddress"]) => FlowClient;
    navigateTo: (session: string, flow?: Dtos["FlowAddress"]) => void;
    suggest: boolean;
    head: Dtos["HistoryHead"];
    catalogChanged: () => void;
    goalReceipts: {
      get(key: string): Dtos["FlowGoalEdit"] | undefined;
      set(key: string, edit: Dtos["FlowGoalEdit"]): void;
      delete(key: string): void;
    };
    current: () => boolean;
    refreshed: () => void;
  };
</script>

<script lang="ts">
  import { ClientError } from "../src/index.ts";
  import { Names, provideNames, type NameSource } from "./names.ts";
  import { onDestroy, tick, untrack } from "svelte";
  import KnowledgeBrowser from "./KnowledgeBrowser.svelte";
  import FlowSuggestion from "./FlowSuggestion.svelte";
  import ProjectStorage from "./ProjectStorage.svelte";
  import ManagementPanel from "./ManagementPanel.svelte";
  import WorktreeDirectory from "./WorktreeDirectory.svelte";
  import FlowLinks from "./FlowLinks.svelte";
  import PreviewBrowser from "./PreviewBrowser.svelte";
  import WatcherDirectory from "./WatcherDirectory.svelte";
  import InboxHistory from "./InboxHistory.svelte";
  import ProviderManager from "./ProviderManager.svelte";
  import ModelDefinitions from "./ModelDefinitions.svelte";
  import McpBrowser from "./McpBrowser.svelte";
  import MediaSettings from "./MediaSettings.svelte";
  import AnswerText from "./AnswerText.svelte";
  import WorkMark from "./WorkMark.svelte";
  import LeaveReview from "./LeaveReview.svelte";
  import { SWITCH_CONTROLS, heldBack, saveShortcut } from "./edit-guard.ts";
  let { target }: { target: OperatorPanelsTarget } = $props();
  const names = new Names(untrack(() => target.directory));
  provideNames(names);
  let dialog: HTMLDialogElement;
  /** The panel on screen. Panels with an editor expose leave(then), which asks before unsaved edits are lost. */
  let guarded = $state<{ leave(then: () => void): void }>();
  let leaving = $state<() => void>();
  const goalDirty = () => mode === "goal" && edit && text !== (panel?.goal?.objective.text ?? "");
  function leave(then: () => void) {
    if (goalDirty()) leaving = then;
    else if (guarded) guarded.leave(then);
    else then();
  }
  function close() { leave(() => dialog.close()); }

  // The window is not modal, so the rail stays clickable: choosing another Session (or disconnecting) closes
  // this conversation and its panels. Ask first, then repeat the click. Closing the tab asks through the browser.
  let replaying = false;
  function switchAway(event: MouseEvent) {
    if (replaying || !dialog?.open || !(event.target instanceof Element)) return;
    const link = event.target.closest<HTMLElement>(SWITCH_CONTROLS);
    if (!link || dialog.contains(link)) return;
    const repeat = () => { replaying = true; try { link.click(); } finally { replaying = false; } };
    if (!heldBack(leave, repeat)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
  }
  function unloading(event: BeforeUnloadEvent) {
    if (dialog?.open && heldBack(leave, () => {})) event.preventDefault();
  }
  $effect(() => {
    document.addEventListener("click", switchAway, true);
    return () => document.removeEventListener("click", switchAway, true);
  });
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await saveGoal()) then?.();
  }
  let field = $state<HTMLInputElement>();
  let observedHead = $state.raw<Dtos["HistoryHead"]>();
  const titles = {providers:"Providers", suggest:"Suggest a reusable Flow", storage:"Project storage", workspace:"Flow Workspace", worktrees:"Worktrees", inbox:"Inbox History", links:"Links", previews:"Previews", management:"Management Session", watchers:"Watchers", history:"Search history", goal:"Manage goal", memory:"Knowledge", mcp:"MCP servers", media:"Media generation", models:"Models and aliases", aliases:"Models and aliases"} as const;
  let mode = $state<keyof typeof titles>("history");
  let mcp = $state.raw<Dtos["OverviewMcp"] | null>();
  let workspace = $state.raw<Dtos["WorkbenchWorkspace"] | null>();
  let servers = $derived(mcp?.servers.filter(row => (row.name.text + " " + row.state + " " + row.transport).toLowerCase().includes(query.trim().toLowerCase())) ?? []);
  let query = $state("");
  let scope = $state<Dtos["SearchHistoryScope"]>("session");
  let result = $state.raw<Dtos["SearchHistoryResponse"]>();
  let index = $state(0);
  let preview = $state<HTMLElement>();
  let panel = $state.raw<Dtos["FlowGoalPanel"]>();
  let edit = $state(false);
  let text = $state("");
  let problem = $state("");
  let busy = $state(false);
  let confirmClearGoal = $state(false);
  let read: AbortController | undefined;
  const receiptKey = $derived(target.flow.address.session_id + "/" + target.flow.address.instance_id);
  let pending = $state.raw<Dtos["FlowGoalEdit"]>();
  let origin: HTMLElement;
  let visible = $state(false);
  const hit = $derived(result?.hits[index]);
  function cancel() { read?.abort(); read = undefined; busy = false; }
  onDestroy(cancel);

  async function open(next: typeof mode, button: HTMLElement) {
    if (!target.current()) return;
    if (!dialog.open) return show(next, button);
    // The window is already open: the same panel keeps its place, another one replaces it after the unsaved-edit check.
    if (next === mode) { dialog.querySelector<HTMLElement>("input, textarea, select, button:not([aria-label=Close])")?.focus(); return; }
    leave(() => { if (target.current()) void show(next, button); });
  }
  async function show(next: typeof mode, button: HTMLElement) {
    cancel();
    guarded = undefined; leaving = undefined;
    if (!dialog.open) origin = document.activeElement instanceof HTMLElement && !button.getClientRects().length ? document.activeElement : button;
    // Each panel starts clean, so a panel that stays in the same branch is mounted again.
    visible = false;
    await tick();
    mode = next;
    if (next === "suggest") observedHead = target.head;
    problem = ""; result = undefined; index = 0; query = ""; edit = false; confirmClearGoal = false;
    mcp = workspace = undefined;
    if (next === "goal") { panel = undefined; pending = target.goalReceipts.get(receiptKey); }
    visible = true;
    if (!dialog.open) dialog.show();
    dock(true);
    await tick();
    if (next === "history") field?.focus();
    else if (next === "goal" || next === "workspace" || (next === "mcp" && !target.mcpBrowser)) await load();
    // With no goal yet the only action is to write one: open on the field (a second "Set goal" click was needed before).
    if (next === "goal" && mode === "goal" && dialog.open && panel && !panel.goal && panel.editable && !pending && !edit) {
      text = ""; edit = true;
      await tick();
      dialog.querySelector("textarea")?.focus();
    }
  }

  // The shell element is kept so the reserved room is released even when the conversation is replaced while the window is open.
  let shellRef: Element | null = null;
  const dock = (on: boolean) => {
    if (on) shellRef = dialog.closest(".shell");
    shellRef?.classList.toggle("has-panel-window", on);
    if (!on) shellRef = null;
  };
  onDestroy(() => dock(false));
  function windowKeys(event: KeyboardEvent) {
    if (event.key === "Escape" && !event.defaultPrevented && !event.isComposing) { event.preventDefault(); close(); }
    else navigate(event);
  }
  /** Esc closes the window from the conversation too, unless the focus is in a field that may use Esc itself. */
  function outsideEscape(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || !dialog?.open || dialog.contains(event.target as Node) ||
        document.querySelector("dialog:modal") || (event.target instanceof HTMLElement && event.target.closest("input, textarea, select, [contenteditable]"))) return;
    event.preventDefault();
    close();
  }

  function navigateTo(session: string, flow?: Dtos["FlowAddress"]) {
    if (!target.current()) return;
    close();
    target.navigateTo(session, flow);
  }
  async function load(command?: Dtos["FlowGoalEdit"]) {
    if (!target.current() || !dialog.open) return;
    cancel();
    const controller = new AbortController();
    read = controller;
    busy = true;
    problem = "";
    try {
      if (mode === "history") {
        const reply = await target.flow.searchHistory(query.trim(), scope, { signal: controller.signal });
        if (read === controller && target.current()) { result = reply; index = 0; }
      } else if (mode === "mcp") {
        const reply = await target.flow.overviewResources({signal:controller.signal});
        if (read === controller && target.current()) mcp = reply.result.mcp ?? null;
      } else if (mode === "workspace") {
        const reply = await target.flow.workspace({ signal: controller.signal });
        if (read === controller && target.current()) workspace = reply.result.workspace ?? null;
      } else {
        const reply = command ? await target.flow.editGoal(command, { signal: controller.signal })
          : await target.flow.goalPanel(pending?.request_id, { signal: controller.signal });
        if (read !== controller || !target.current()) return;
        panel = reply; confirmClearGoal = false;
        if (command || (pending && reply.committed_request === pending.request_id)) { target.goalReceipts.delete(receiptKey); pending = undefined; edit = false; target.refreshed(); }
      }
    } catch (error) {
      if (read === controller && target.current()) {
        problem = error instanceof Error ? error.message : "Request failed";
        // Only an authoritative rejection releases an attempted write; transport loss keeps its exact request.
        if (command && error instanceof ClientError && error.outcome === "not_sent") { target.goalReceipts.delete(receiptKey); pending = undefined; }
      }
    } finally {
      if (read === controller) { read = undefined; busy = false; }
    }
  }
  async function saveGoal(): Promise<boolean> {
    await send("set");
    return !problem && !edit;
  }
  function send(action: Dtos["WorkbenchGoalAction"]): Promise<void> | undefined {
    confirmClearGoal = false;
    if (!panel?.editable || !target.current() || pending) return;
    pending = {flow: panel.flow, head: panel.head, goal_id: panel.goal?.id ?? null,
      expected_revision: panel.goal?.revision ?? null, request_id: crypto.randomUUID(), action,
      text: action === "set" ? text : null};
    panel = undefined;
    target.goalReceipts.set(receiptKey, pending);
    return load(pending);
  }
  function navigate(event: KeyboardEvent) {
    if (mode !== "history" || event.isComposing || event.keyCode === 229) return;
    if (event.key === "Tab" && !event.shiftKey && event.target === field) {
      event.preventDefault();
      scope = scope === "session" ? "project" : "session";
      resetQuery(); if (query.trim()) void load();
    } else if ((event.key === "PageUp" || event.key === "PageDown") && preview) {
      event.preventDefault();
      const line = parseFloat(getComputedStyle(preview).lineHeight) || 20;
      preview.scrollBy({ top: (event.key === "PageUp" ? -10 : 10) * line });
    } else if (event.key === "Enter" && event.target === field) {
      event.preventDefault(); if (query.trim()) void load();
    } else if (["ArrowDown", "ArrowUp"].includes(event.key) && result?.hits.length) {
      event.preventDefault();
      index = Math.max(0, Math.min(result.hits.length - 1, index + (event.key === "ArrowDown" ? 1 : -1)));
      void tick().then(() => dialog.querySelector(".hits [aria-current=true]")?.scrollIntoView({block:"nearest"}));
    }
  }
  function splitSnippet(snippet: string, value: string): [string, string, string] {
    if (!value || (value.startsWith("/") && value.endsWith("/"))) return [snippet, "", ""];
    const at = snippet.toLowerCase().indexOf(value.toLowerCase());
    return at < 0 ? [snippet, "", ""] : [snippet.slice(0, at), snippet.slice(at, at + value.length), snippet.slice(at + value.length)];
  }
  function resetQuery() { cancel(); result = undefined; problem = ""; index = 0; }
  function observedText(value: Dtos["OverviewText"]): string {
    return value.text + (value.truncated ? "…" : "");
  }
</script>

{#if target.suggest}<button type="button" class="command-action" data-command="suggest" onclick={e => open("suggest", e.currentTarget)}>Suggest a reusable Flow</button>{/if}
{#if target.storage}<button type="button" class="command-action" data-command="storage" onclick={e => open("storage", e.currentTarget)}>Project storage</button>{/if}
{#if target.worktrees}<button type="button" class="command-action" data-command="worktrees" onclick={e => open("worktrees", e.currentTarget)}>Worktrees</button>{/if}
{#if target.workspace}<button type="button" class="command-action" data-command="workspace" onclick={e => open("workspace", e.currentTarget)}>Flow Workspace</button>{/if}
{#if target.inboxHistory}<button type="button" class="command-action" data-command="inbox" onclick={e => open("inbox", e.currentTarget)}>Inbox History</button>{/if}
{#if target.management}<button type="button" class="command-action" data-command="atman" onclick={e => open("management", e.currentTarget)}>Management Session</button>{/if}
{#if target.links}<button type="button" class="command-action" data-command="links" onclick={e => open("links", e.currentTarget)}>Links</button>{/if}
{#if target.previews}<button type="button" class="command-action" data-command="previews" onclick={e => open("previews", e.currentTarget)}>Previews</button>{/if}
{#if target.watchers}<button type="button" class="command-action" data-command="watchers" onclick={e => open("watchers", e.currentTarget)}>Watchers</button>{/if}
{#if target.providers}<button type="button" class="command-action" data-command="providers" onclick={e => open("providers", e.currentTarget)}>Manage providers</button>{/if}
{#if target.definitions}
  <button type="button" class="command-action" data-command="models" onclick={e => open("models", e.currentTarget)}>Manage models</button>
  <button type="button" class="command-action" data-command="aliases" onclick={e => open("aliases", e.currentTarget)}>Manage aliases</button>
{/if}
{#if target.memory}<button type="button" class="command-action" data-command="memory" onclick={e => open("memory", e.currentTarget)}>Knowledge</button>{/if}
{#if target.mediaSettings}<button type="button" class="command-action" data-command="media" onclick={e => open("media", e.currentTarget)}>Media generation</button>{/if}
{#if target.mcp}<button type="button" class="command-action" data-command="mcp" onclick={e => open("mcp", e.currentTarget)}>MCP servers</button>{/if}
{#if target.history}<button type="button" data-command="history" title="Search history (Ctrl K)" aria-label="Search history" onclick={e => open("history", e.currentTarget)}><span aria-hidden="true">⌕</span><span class="bar-label">history</span></button>{/if}
{#if target.goals}<button type="button" data-command="goal" data-flow={target.flow.address.session_id + "/" + target.flow.address.instance_id} title="Manage goal (Ctrl Y)" aria-label="Manage goal" onclick={e => open("goal", e.currentTarget)}><span aria-hidden="true">◎</span><span class="bar-label">goal</span></button>{/if}
<svelte:window onkeydown={outsideEscape} onbeforeunload={unloading} />
<dialog class="panel-window" bind:this={dialog} aria-label={titles[mode]} onkeydown={windowKeys} oncancel={event => {event.preventDefault(); close();}}
  onclose={() => { if (dialog.open) return; visible = false; cancel(); dock(false); if (origin?.isConnected && !document.querySelector("dialog[open]")) origin.focus({preventScroll:true}); }}>
  <header><strong>{titles[mode]}</strong><span class="close-hint" aria-hidden="true">Esc</span><button type="button" class="icon" aria-label="Close" title="Close (Esc)" onclick={close}>×</button></header>
  <div class="window-body">
  {#if mode === "history"}
    <form onsubmit={e => {e.preventDefault(); if (query.trim()) void load();}}>
      <input bind:this={field} aria-label="Search past messages" maxlength="512" bind:value={query} oninput={resetQuery} placeholder="Text or /pattern/" />
      <select aria-label="Search scope" bind:value={scope} onchange={() => {resetQuery(); if (query.trim()) void load();}}>
        <option value="session">This Session</option><option value="project">Whole project</option>
      </select>
      <button disabled={!query.trim() || busy}>Search</button>
    </form>
    {#if result}
      <div class="hits" aria-label="History matches">
        {#each result.hits as row, i}
          {@const parts = splitSnippet(row.snippet, result.query)}
          <button aria-current={index === i} onclick={() => index = i}>
            <small>{row.kind} · {names.sessionLabel(row.session)} · {row.sequence}</small><span>{parts[0]}{#if parts[1]}<mark>{parts[1]}</mark>{/if}{parts[2]}</span>
          </button>
        {:else}<p>No matching messages.</p>{/each}
      </div>
      {#if hit}{#key hit}<section bind:this={preview} class="preview" aria-label="History preview"><AnswerText text={hit.preview.join("\n\n") || hit.snippet}/></section>{/key}{/if}
      {#each result.warnings as warning}<p>{warning}</p>{/each}
    {/if}
  {:else if mode === "suggest"}
    {#if visible && observedHead}<FlowSuggestion flow={target.flow} head={observedHead} current={() => target.current() && observedHead?.branch === target.head.branch && observedHead.version === target.head.version} />{/if}
  {:else if mode === "storage"}
    {#if visible}<ProjectStorage flow={target.flow} current={target.current}/>{/if}
  {:else if mode === "inbox"}
    {#if visible}<InboxHistory flow={target.flow} current={target.current}/>{/if}
  {:else if mode === "worktrees"}
    {#if visible}<WorktreeDirectory flow={target.flow} current={target.current} changeSupported={target.changeWorktree} {navigateTo}/>{/if}
  {:else if mode === "management"}
    {#if visible && target.management}<ManagementPanel bind:this={guarded} api={target.management} focus={target.flow.address} current={target.current} {navigateTo}/>{/if}
  {:else if mode === "links"}
    {#if visible}<FlowLinks flow={target.flow} current={target.current} {navigateTo}/>{/if}
  {:else if mode === "previews"}
    {#if visible && target.previews}<PreviewBrowser api={target.previews.api} projectRoot={target.previews.projectRoot} current={target.current} />{/if}
  {:else if mode === "watchers"}
    {#if visible}<WatcherDirectory bind:this={guarded} flow={target.flow} current={target.current} flowAt={target.flowAt} cancelSupported={target.cancelWatcher} saveSupported={target.saveWatcher} timersSupported={target.timers} cancelTimerSupported={target.cancelTimer} {navigateTo}/>{/if}
  {:else if mode === "workspace"}
    {#if workspace}
      <dl class="workspace-details">
        <dt>Workspace</dt><dd>{observedText(workspace.id)} · {workspace.kind === "allocate" ? "Allocation" : "Shared"}</dd>
        <dt>Path</dt><dd>{observedText(workspace.path)}</dd>
        <dt>Repository</dt><dd>{observedText(workspace.repository)}</dd>
        {#if workspace.sponsor}<dt>Sponsor</dt><dd>{workspace.sponsor.session_id} / {workspace.sponsor.instance_id}</dd>{/if}
        {#if workspace.allocation_base}<dt>Base</dt><dd>{observedText(workspace.allocation_base)}</dd>{/if}
        {#if workspace.registry_state}<dt>Registry</dt><dd>{observedText(workspace.registry_state).replaceAll("_", " ")}{workspace.retained ? " · Retained" : ""}</dd>{/if}
        <dt>Checkout</dt>
        {#if workspace.checkout.state === "available"}
          <dd>{workspace.checkout.branch ? observedText(workspace.checkout.branch) : "Detached"} · {workspace.checkout.dirty ? "Dirty" : "Clean"}</dd>
          <dt>HEAD</dt><dd>{observedText(workspace.checkout.head)}</dd>
        {:else if workspace.checkout.state === "unavailable"}
          <dd>{observedText(workspace.checkout.reason)}</dd>
        {:else}
          <dd>{workspace.checkout.state === "missing" ? "Checkout missing" : "No registry entry"}</dd>
        {/if}
      </dl>
    {:else if workspace === null}
      <p>This Flow has no recorded workspace binding.</p>
    {/if}
    <button type="button" disabled={busy} onclick={() => load()}>Refresh</button>
  {:else if mode === "providers"}
    {#if visible}<ProviderManager bind:this={guarded} loginAvailable={target.providerLogin} accountAvailable={target.providerAccount} testAvailable={target.providerTest} flow={target.flow} current={target.current} refreshed={target.catalogChanged}/>{/if}
  {:else if mode === "models" || mode === "aliases"}
    {#if visible}<ModelDefinitions bind:this={guarded} testAvailable={target.modelTest} initial={mode} flow={target.flow} current={target.current} refreshed={target.catalogChanged}/>{/if}
  {:else if mode === "media"}
    {#if visible}<MediaSettings bind:this={guarded} flow={target.flow} current={target.current}/>{/if}
  {:else if mode === "memory"}
    {#if visible}<KnowledgeBrowser bind:this={guarded} flow={target.flow} current={target.current} management={target.knowledgeEdit} organize={target.knowledgeOrganize}/>{/if}
  {:else if mode === "mcp" && target.mcpBrowser}
    {#if visible}<McpBrowser bind:this={guarded} flow={target.flow} current={target.current} management={target.mcpConfig}/>{/if}
  {:else if mode === "mcp"}
    <form onsubmit={e => { e.preventDefault(); void load(); }}>
      <input aria-label="Filter MCP servers" placeholder="Filter servers…" bind:value={query} />
      <button disabled={busy}>Refresh</button>
    </form>
    {#if mcp}<p>{mcp.connected} / {mcp.total} connected</p>
      {#each servers as server}
        <p><strong>{server.name.text}</strong> · {server.transport} · {server.state}{server.tool_count != null ? " · " + server.tool_count + " tools" : ""}</p>
      {:else}<p>No matching servers.</p>{/each}
      {#if mcp.servers.length < mcp.total}<p>Showing {mcp.servers.length} of {mcp.total} servers.</p>{/if}
    {:else if mcp === null}<p>No MCP status reported for this Flow.</p>{/if}
  {:else if pending}
    <p>{busy ? "Applying goal change…" : "This change has an outstanding receipt."}</p>
    {#if !busy}<button onclick={() => load(pending)}>Retry original change</button><button onclick={() => load()}>Check receipt</button>{#if panel && !panel.committed_request}<button onclick={() => { target.goalReceipts.delete(receiptKey); pending = undefined; edit = false; }}>Return to observed goal</button>{/if}{/if}
  {:else if panel}
    {#if edit}
      {#if leaving}<LeaveReview what="this goal" {busy} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; edit = false; then?.(); }} cancel={() => leaving = undefined}/>{/if}
      <form class="edit" use:saveShortcut onsubmit={e => {e.preventDefault(); void saveGoal();}}>
        <textarea aria-label="Goal objective" rows="5" bind:value={text}></textarea>
        <div><button type="button" onclick={() => leave(() => edit = false)}>Cancel</button><button disabled={!text.trim() || busy}>Save goal</button></div>
      </form>
    {:else}
      {#if panel.goal}
        <small>{panel.goal.status} {panel.goal.pause_reason?.replaceAll("_", " ") ?? ""}</small>
        <p class="objective">{panel.goal.objective.text}{panel.goal.objective.truncated ? "…" : ""}</p>
      {:else}<p>No goal set.</p>{/if}
      {#if panel.editable}<div class="actions">
        <button disabled={busy || panel.goal?.objective.truncated} onclick={() => {text = panel?.goal?.objective.text ?? ""; edit = true; void tick().then(() => dialog.querySelector("textarea")?.focus());}}>{panel.goal ? "Edit" : "Set goal"}</button>
        {#if panel.goal}
          <button disabled={busy || panel.goal.pause_reason === "parent_requested"} onclick={() => send(panel?.goal?.status === "active" ? "pause" : "resume")}>{panel.goal.status === "active" ? "Pause" : "Resume and start turn"}</button>
          {#if confirmClearGoal}
            <button type="button" class="danger" disabled={busy} onclick={() => { confirmClearGoal = false; void send("clear"); }}>Confirm clear</button>
            <button type="button" disabled={busy} onclick={() => { confirmClearGoal = false; }}>Cancel</button>
          {:else}
            <button type="button" disabled={busy} onclick={() => { confirmClearGoal = true; }}>Clear goal</button>
          {/if}
        {/if}
      </div>{/if}
    {/if}
  {/if}
  {#if busy}<span role="status"><WorkMark running /> {mode === "history" ? "Searching…" : "Working…"}</span>{/if}
  {#if problem}<p role="alert">{problem}</p>{#if !pending && mode === "goal"}<button onclick={() => { edit = false; void load(); }}>Reload goal</button>{/if}{/if}
  </div>
</dialog>

<style>
  /* A window floating over the right of the conversation on wide screens, the whole screen on narrow ones. */
  dialog.panel-window { position: fixed; margin: 0; padding: 0; inset: var(--bar-height) 0 var(--panel-bottom, 0px) auto; inline-size: var(--window-width); block-size: auto; max-block-size: none;
    background: var(--panel); color: var(--fg); border: 0; border-inline-start: 3px solid var(--accent); font: inherit; z-index: 4; }
  dialog.panel-window[open] { display: flex; flex-direction: column; }
  .window-body { flex: 1 1 auto; min-block-size: 0; overflow: auto; overscroll-behavior: contain; padding: 12px; display: grid; gap: 12px; align-content: start; }
  /* Narrow: the window takes the whole width but still ends above the composer and the approval review, as the terminal's windows do
     (render_window_layers keeps the input box on top). */
  @media (width < 936px) {
    dialog.panel-window { inset: var(--bar-height) 0 var(--panel-bottom, 0px) 0; inline-size: auto; border-inline-start: 0; }
  }
  header, form, .actions { display: flex; align-items: center; gap: 1ch; }
  header { background: var(--band); min-block-size: var(--row-h); padding-inline: 12px 0; flex: none; }
  header strong { flex: 1; min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .close-hint { color: var(--muted); font-size: var(--fs-xs); }
  header button { min-inline-size: var(--row-h); min-block-size: var(--row-h); }
  dialog.panel-window.panel-window > header > button.icon { inline-size: var(--row-h); min-inline-size: var(--row-h); min-block-size: var(--row-h); padding: 0; background: transparent; color: var(--muted); }
  dialog.panel-window.panel-window > header > button.icon:not(:disabled):is(:hover, :focus-visible) { background: var(--work-hover); color: var(--fg); }
  dialog.panel-window.panel-window .window-body :global(button) {
    inline-size: auto;
    min-block-size: var(--row-h);
    justify-content: center;
    padding: 0.45rem 1.2ch;
    background: var(--band);
    color: var(--fg);
    font: var(--fs) var(--atman-mono);
  }
  dialog.panel-window.panel-window .window-body :global(button:not(:disabled, [aria-disabled="true"]):is(:hover, :focus-visible)) { background: var(--hover); color: var(--fg); }
  dialog.panel-window.panel-window .window-body :global(button.primary) { background: var(--accent); color: var(--on-accent); font-weight: 700; }
  dialog.panel-window.panel-window .window-body :global(button.primary:not(:disabled):hover) { background: color-mix(in srgb, var(--accent) 82%, var(--fg)); }
  dialog.panel-window.panel-window .window-body :global(button.danger) { color: var(--danger); }
  dialog.panel-window.panel-window .window-body :global(nav > button) { flex: none; }
  dialog.panel-window.panel-window .window-body :global(:is(.rows, .hits) button) { inline-size: 100%; justify-content: space-between; text-align: start; background: transparent; }
  dialog.panel-window.panel-window .window-body :global(button:is(.group-head, .record)) { inline-size: 100%; justify-content: flex-start; text-align: start; }
  dialog.panel-window.panel-window .window-body :global(.record) { background: var(--surface); }
  dialog.panel-window.panel-window .window-body :global(button[aria-pressed="true"].tab) { background: var(--tab-on); color: var(--accent); }
  dialog.panel-window.panel-window .window-body :global(nav.editor-actions) {
    position: sticky;
    inset-block-end: -12px;
    z-index: 1;
    background: var(--panel);
    padding-block: 0.55rem;
    border-block-start: 1px solid var(--line);
  }
  mark { background: transparent; color: var(--accent); font-weight: bold; }
  form select { padding: .35lh .6ch; border: 1px solid var(--line); color: var(--fg); background-color: var(--bg); font: inherit; max-width: 42%; }
  form input { min-width: 0; flex: 1; }
  .hits, .preview { overflow: auto; max-height: 26dvh; overscroll-behavior: contain; }
  .hits button { display: flex; width: 100%; text-align: start; gap: 2ch; border: 0; background: transparent; }
  .hits button[aria-current="true"] { background: var(--work-hover); }
  .hits span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hits small { white-space: nowrap; } small { color: var(--work-meta); }
  .preview, .objective { white-space: pre-wrap; overflow-wrap: anywhere; font: inherit; }
  .preview { border-block-start: 1px dotted var(--work-rail); padding-block-start: .7lh; }
  .edit { display: grid; } textarea { width: 100%; font: inherit; }
  .workspace-details { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: .45lh 2ch; }
  .workspace-details dt { color: var(--muted); }
  .workspace-details dd { margin: 0; overflow-wrap: anywhere; }
</style>

<script lang="ts">
  import { onDestroy, onMount, tick, untrack } from "svelte";

  export type LandingProjectOption = {
    root: string;
    label: string;
    pinned?: boolean;
    count?: number;
  };

  export type LandingConsoleState = {
    host: string;
    projects: readonly LandingProjectOption[];
    canCreate: boolean;
    canBrowseFolders: boolean;
    providerCheck?: (() => Promise<{ configured: boolean }>) | undefined;
    subscribeSettings?: ((listener: () => void) => () => void) | undefined;
    openProviders?: (() => void) | undefined;
    browseFolders: (trigger: HTMLElement) => void;
    submitPrompt: (text: string, projectRoot: string, sessionId: string) => Promise<void>;
  };

  let initialProps: LandingConsoleState = $props();
  let view = $state.raw<LandingConsoleState>(untrack(() => ({ ...initialProps })));

  export function update(next: LandingConsoleState): void {
    view = next;
  }

  let draft = $state("");
  let projectChoice = $state("");
  let customPath = $state("");
  let busy = $state(false);
  let error = $state("");
  let providerStatus = $state<"unknown" | "configured" | "empty">("unknown");
  let editor = $state<HTMLTextAreaElement>();
  let pathInput = $state<HTMLInputElement>();
  let composing = false;
  let probe: AbortController | undefined;
  let pendingSubmit: { sessionId: string; text: string; projectRoot: string } | undefined;

  const starters = [
    {
      label: "Explore repository",
      prompt: "Explore this project's architecture, main entry points, and data flow.",
    },
    {
      label: "Trace & fix a bug",
      prompt: "Help me trace the root cause of a bug and implement a minimal fix with tests.",
    },
    {
      label: "Plan a feature",
      prompt: "Design and plan a new feature step by step before writing code.",
    },
    {
      label: "Check status & tests",
      prompt: "Inspect workspace status, run the test suite, and report anything failing.",
    },
  ] as const;

  let activeProject = $derived.by(() => {
    if (projectChoice === "__none__") return "";
    if (projectChoice === "__custom__" || view.projects.length === 0) return customPath.trim();
    if (projectChoice && view.projects.some((project) => project.root === projectChoice)) return projectChoice;
    return view.projects[0]?.root ?? "";
  });

  let showCustomPath = $derived(view.projects.length === 0 || projectChoice === "__custom__");

  async function refreshProviderStatus(): Promise<void> {
    probe?.abort();
    const check = view.providerCheck;
    if (!check) {
      providerStatus = "unknown";
      return;
    }
    const call = new AbortController();
    probe = call;
    try {
      const result = await check();
      if (probe === call && !call.signal.aborted) {
        providerStatus = result.configured ? "configured" : "empty";
      }
    } catch {
      if (probe === call && !call.signal.aborted) providerStatus = "unknown";
    }
  }

  $effect(() => {
    void view.host;
    void view.providerCheck;
    void refreshProviderStatus();
  });

  $effect(() => {
    const sub = view.subscribeSettings;
    if (!sub) return;
    return sub(() => { void refreshProviderStatus(); });
  });

  onMount(() => {
    void tick().then(() => {
      if (!document.querySelector("dialog[open]") && editor?.isConnected) {
        editor.focus({ preventScroll: true });
      }
    });
  });

  onDestroy(() => {
    probe?.abort();
    probe = undefined;
  });

  function insertNewline(): void {
    const field = editor;
    if (!field || busy) return;
    const start = field.selectionStart ?? draft.length;
    const end = field.selectionEnd ?? draft.length;
    draft = draft.slice(0, start) + "\n" + draft.slice(end);
    void tick().then(() => {
      if (!editor?.isConnected) return;
      editor.focus({ preventScroll: true });
      editor.setSelectionRange(start + 1, start + 1);
    });
  }

  function applyStarter(prompt: string): void {
    if (busy) return;
    draft = draft.trim() ? `${draft.trimEnd()}\n\n${prompt}` : prompt;
    void tick().then(() => {
      if (!editor?.isConnected) return;
      editor.focus({ preventScroll: true });
      const end = editor.value.length;
      editor.setSelectionRange(end, end);
    });
  }

  function selectProject(next: string): void {
    projectChoice = next;
    error = "";
    if (next === "__custom__") {
      void tick().then(() => pathInput?.focus({ preventScroll: true }));
    } else {
      editor?.focus({ preventScroll: true });
    }
  }

  async function submit(): Promise<void> {
    const text = draft.trim();
    if (!text || busy || !view.canCreate) return;
    if (!pendingSubmit || pendingSubmit.text !== draft || pendingSubmit.projectRoot !== activeProject) {
      pendingSubmit = { sessionId: crypto.randomUUID(), text: draft, projectRoot: activeProject };
    }
    const targetSessionId = pendingSubmit.sessionId;
    busy = true;
    error = "";
    try {
      await view.submitPrompt(draft, activeProject, targetSessionId);
      pendingSubmit = undefined;
    } catch (caught) {
      error = caught instanceof Error ? caught.message : "Could not start Session.";
    } finally {
      busy = false;
    }
  }

  function onKeydown(event: KeyboardEvent): void {
    if (event.isComposing || composing || event.keyCode === 229 || event.altKey || event.metaKey) return;
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (!event.repeat) void submit();
    }
  }
</script>

<section class="landing-console" aria-label="Start a conversation">
  <header class="landing-head">
    <div class="landing-brand">
      <span class="chip">∴ atman</span>
      <span class="landing-host">@{view.host}</span>
    </div>
    <h2 class="landing-title">Ready when you are.</h2>
    <p class="landing-sub">Pick a workspace or type a task to open a Session and begin streaming.</p>
  </header>

  {#if providerStatus === "empty"}
    <div class="provider-setup" role="status">
      <div class="provider-setup-copy">
        <strong>No model provider configured on @{view.host}</strong>
        <span>Add an API key or provider preset before running turns. You can still prepare a Session or configure providers right now.</span>
      </div>
      {#if view.openProviders}
        <button type="button" class="primary" onclick={() => view.openProviders?.()}>Manage providers</button>
      {/if}
    </div>
  {/if}

  <form class="input-console landing-form" onsubmit={(event) => { event.preventDefault(); void submit(); }}>
    <div class="console-top">
      <div class="input-heading">
        <span class="prompt" aria-hidden="true">&gt;</span>
        {#if view.projects.length > 0}
          <select class="workspace-select" aria-label="Target workspace" value={projectChoice || view.projects[0]?.root || "__none__"}
            disabled={busy} onchange={(event) => selectProject(event.currentTarget.value)}>
            {#each view.projects as project (project.root)}
              <option value={project.root}>{project.label}{project.pinned ? " ★" : ""}</option>
            {/each}
            <option value="__custom__">Enter directory path…</option>
            <option value="__none__">Host default (no project)</option>
          </select>
        {:else}
          <span class="console-target">New Session</span>
        {/if}
      </div>
      <div class="top-controls">
        {#if view.canBrowseFolders}
          <button type="button" class="console-button" disabled={busy}
            onclick={(event) => view.browseFolders(event.currentTarget)}>Browse folders…</button>
        {/if}
      </div>
    </div>

    {#if showCustomPath}
      <div class="landing-path-bar">
        <input bind:this={pathInput} class="landing-path-input" type="text" aria-label="Project directory path"
          placeholder="Project directory path (optional, e.g. /path/to/repo)" spellcheck="false" autocomplete="off"
          readonly={busy} bind:value={customPath} />
      </div>
    {/if}

    <textarea bind:this={editor} rows="3" aria-label="Start a new conversation"
      placeholder={view.canCreate ? "Message… (Enter to send, Shift+Enter for newline)" : "Session creation is unavailable on this host."}
      readonly={busy || !view.canCreate}
      bind:value={draft}
      oncompositionstart={() => { composing = true; }}
      oncompositionend={() => { composing = false; }}
      onkeydown={onKeydown}></textarea>

    <div class="console-bottom">
      <div class="model-settings">
        <span class="target-note" title={activeProject || "Host default workspace"}>
          {busy ? "Creating Session…" : activeProject || "Host default workspace"}
        </span>
      </div>
      <div class="composer-buttons">
        <button type="button" class="console-button" aria-label="Insert newline" title="Insert newline"
          disabled={busy || !view.canCreate} onclick={insertNewline}>↵</button>
        <button type="submit" class="console-button send" aria-label="Start Session and send" title="Start Session and send"
          disabled={busy || !view.canCreate || !draft.trim()}>↑</button>
      </div>
    </div>
  </form>

  {#if error}
    <p class="landing-error" role="alert">{error}</p>
  {/if}

  <div class="starter-grid" role="group" aria-label="Quick start prompts">
    {#each starters as starter (starter.label)}
      <button type="button" class="starter-card" disabled={busy || !view.canCreate}
        onclick={() => applyStarter(starter.prompt)}>
        <strong>{starter.label}</strong>
        <span>{starter.prompt}</span>
      </button>
    {/each}
  </div>
</section>

<style>
  .landing-console {
    inline-size: min(100%, var(--read-width));
    margin-inline: auto;
    padding-block: clamp(1rem, 4vh, 2.5rem) 1.25rem;
    display: grid;
    gap: 1rem;
    font-family: var(--atman-mono);
  }
  .landing-head {
    display: grid;
    gap: 0.4rem;
  }
  .landing-brand {
    display: flex;
    align-items: center;
    gap: 1ch;
  }
  .landing-host {
    color: var(--accent);
    font-size: var(--fs-xs);
  }
  .landing-title {
    margin: 0;
    font-size: var(--fs-l);
    color: var(--heading);
    font-weight: 700;
  }
  .landing-sub {
    margin: 0;
    color: var(--muted);
    font-size: var(--fs-xs);
    line-height: 1.5;
  }
  .provider-setup {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem 1.5ch;
    padding: 0.75rem 1.5ch;
    background: var(--panel);
    border: 1px solid var(--line);
    border-inline-start: 3px solid var(--warn);
  }
  .provider-setup-copy {
    display: grid;
    gap: 0.2rem;
    min-inline-size: 0;
    flex: 1 1 24ch;
  }
  .provider-setup-copy strong {
    font-size: var(--fs);
    color: var(--warn);
  }
  .provider-setup-copy span {
    font-size: var(--fs-xs);
    color: var(--muted);
    line-height: 1.45;
  }
  .landing-form {
    border: 1px solid var(--console-border);
    background: var(--bg);
    display: grid;
  }
  .landing-form:focus-within {
    border-color: var(--accent);
  }
  .console-top,
  .console-bottom {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.45rem;
    min-inline-size: 0;
    padding: 0.2rem 0.65rem;
    background: var(--surface);
  }
  .console-top {
    min-block-size: 2.1rem;
    border-block-end: 1px solid var(--line);
  }
  .console-bottom {
    min-block-size: 2.1rem;
    border-block-start: 1px solid var(--line);
  }
  .input-heading,
  .top-controls,
  .model-settings,
  .composer-buttons {
    display: flex;
    align-items: center;
    gap: 0.45rem;
    min-inline-size: 0;
  }
  .composer-buttons {
    flex: none;
  }
  .prompt {
    color: var(--accent);
    font-weight: 700;
    font-size: var(--fs);
  }
  .console-target,
  .target-note {
    color: var(--muted);
    font-size: var(--fs-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .workspace-select {
    min-inline-size: 0;
    max-inline-size: min(34ch, 55vw);
    border: 0;
    background-color: transparent;
    color: var(--fg);
    padding: 0.25rem 2.6ch 0.25rem 0.4rem;
    font-size: var(--fs-xs);
  }
  .workspace-select:hover,
  .workspace-select:focus-visible {
    background-color: var(--hover);
  }
  .landing-path-bar {
    border-block-end: 1px solid var(--line);
    background: var(--band);
  }
  .landing-path-input {
    border: 0;
    background: transparent;
    padding: 0.45rem 0.85rem;
    font-size: var(--fs-xs);
    color: var(--fg);
  }
  textarea {
    --editor-padding: 0.7rem;
    display: block;
    inline-size: 100%;
    field-sizing: content;
    min-block-size: min(26dvh, calc(3lh + 2 * var(--editor-padding)));
    max-block-size: min(36dvh, calc(12lh + 2 * var(--editor-padding)));
    padding: var(--editor-padding) 0.85rem;
    border: 0;
    resize: none;
    background: transparent;
    color: var(--fg);
    font: var(--fs)/1.5 var(--atman-mono);
    caret-color: var(--accent);
  }
  textarea::placeholder {
    color: var(--faint);
  }
  textarea:focus-visible {
    outline: 0;
  }
  .console-button {
    min-block-size: 1.85rem;
    padding: 0.2rem 0.55rem;
    border: 0;
    border-radius: 0;
    background: transparent;
    color: var(--muted);
    font-size: var(--fs-xs);
    white-space: nowrap;
  }
  .console-button:not(:disabled):hover {
    background: var(--hover);
    color: var(--fg);
  }
  .console-button.send:not(:disabled) {
    background: var(--accent);
    color: var(--on-accent);
    font-weight: 700;
    padding-inline: 0.85rem;
  }
  .console-button.send:not(:disabled):hover {
    background: color-mix(in srgb, var(--accent) 82%, var(--fg));
    color: var(--on-accent);
  }
  .landing-error {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  .starter-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 0.5rem;
  }
  .starter-card {
    display: grid;
    gap: 0.2rem;
    align-content: start;
    text-align: start;
    padding: 0.65rem 1.2ch;
    background: var(--surface);
    border: 0;
    border-inline-start: 2px solid var(--line);
    color: var(--fg);
  }
  .starter-card:not(:disabled):hover,
  .starter-card:not(:disabled):focus-visible {
    background: var(--hover);
    border-inline-start-color: var(--accent);
  }
  .starter-card strong {
    font-size: var(--fs-xs);
    color: var(--fg);
  }
  .starter-card span {
    font-size: var(--fs-xs);
    color: var(--muted);
    line-height: 1.4;
    overflow-wrap: anywhere;
  }
  @media (width < 624px) {
    .starter-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .console-top,
    .console-bottom {
      padding: 0.15rem 0.45rem;
    }
    textarea {
      padding: 0.55rem 0.65rem;
    }
  }
  @media (pointer: coarse) {
    textarea,
    .landing-path-input,
    .workspace-select {
      font-size: max(1rem, 16px);
    }
    .console-button {
      min-block-size: 40px;
    }
    .composer-buttons button {
      min-inline-size: 42px;
    }
  }
</style>

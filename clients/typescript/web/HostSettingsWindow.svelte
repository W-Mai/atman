<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import { createHostSettingsFlow, type HostSettingsTarget } from "./host-settings.ts";
  import ProviderManager from "./ProviderManager.svelte";
  import ModelDefinitions from "./ModelDefinitions.svelte";
  import McpSettings from "./McpSettings.svelte";
  import MediaSettings from "./MediaSettings.svelte";
  import { SWITCH_CONTROLS, heldBack } from "./edit-guard.ts";

  type Mode = "providers" | "models" | "aliases" | "mcp" | "media";

  let { target, hasFlowCommands }: { target: HostSettingsTarget | undefined; hasFlowCommands: boolean } = $props();

  const titles: Record<Mode, string> = {
    providers: "Providers",
    models: "Models and aliases",
    aliases: "Models and aliases",
    mcp: "MCP servers",
    media: "Media generation",
  };

  let dialog: HTMLDialogElement;
  let guarded = $state<{ leave(then: () => void): void }>();
  let mode = $state<Mode>("providers");
  let visible = $state(false);
  let origin: HTMLElement | undefined;
  let shellRef: Element | null = null;
  let replaying = false;

  let flow = $derived(target ? createHostSettingsFlow(target.api) : undefined);

  const dock = (on: boolean) => {
    if (on) shellRef = dialog?.closest(".shell") ?? null;
    shellRef?.classList.toggle("has-panel-window", on);
    if (!on) shellRef = null;
  };
  onDestroy(() => dock(false));

  $effect(() => {
    if ((!target || hasFlowCommands) && dialog?.open) {
      visible = false;
      dialog.close();
      dock(false);
    }
  });

  function leave(then: () => void) {
    if (guarded) guarded.leave(then);
    else then();
  }

  function close() {
    leave(() => dialog.close());
  }

  function switchAway(event: MouseEvent) {
    if (replaying || !dialog?.open || !(event.target instanceof Element)) return;
    const link = event.target.closest<HTMLElement>(SWITCH_CONTROLS);
    if (!link || dialog.contains(link)) return;
    const repeat = () => {
      replaying = true;
      try { link.click(); } finally { replaying = false; }
    };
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

  function windowKeys(event: KeyboardEvent) {
    if (event.key === "Escape" && !event.defaultPrevented && !event.isComposing) {
      event.preventDefault();
      close();
    }
  }

  function outsideEscape(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || !dialog?.open ||
        dialog.contains(event.target as Node) || document.querySelector("dialog:modal") ||
        (event.target instanceof HTMLElement && event.target.closest("input, textarea, select, [contenteditable]"))) return;
    event.preventDefault();
    close();
  }

  export async function open(next: Mode, button?: HTMLElement): Promise<void> {
    if (!target?.current()) return;
    if (!dialog.open) return show(next, button);
    if (next === mode) {
      dialog.querySelector<HTMLElement>("input, textarea, select, button:not([aria-label=Close])")?.focus();
      return;
    }
    leave(() => { if (target?.current()) void show(next, button); });
  }

  async function show(next: Mode, button?: HTMLElement): Promise<void> {
    guarded = undefined;
    if (!dialog.open) {
      origin = button && document.activeElement instanceof HTMLElement && !button.getClientRects().length
        ? document.activeElement
        : button;
    }
    visible = false;
    await tick();
    mode = next;
    visible = true;
    if (!dialog.open) dialog.show();
    dock(true);
    await tick();
    dialog.querySelector<HTMLElement>("input, textarea, select, button:not([aria-label=Close])")?.focus();
  }
</script>

{#if target && !hasFlowCommands}
  {#if target.providers}<button type="button" class="command-action" data-command="providers" onclick={e => void open("providers", e.currentTarget)}>Manage providers</button>{/if}
  {#if target.definitions}
    <button type="button" class="command-action" data-command="models" onclick={e => void open("models", e.currentTarget)}>Manage models</button>
    <button type="button" class="command-action" data-command="aliases" onclick={e => void open("aliases", e.currentTarget)}>Manage aliases</button>
  {/if}
  {#if target.mediaSettings}<button type="button" class="command-action" data-command="media" onclick={e => void open("media", e.currentTarget)}>Media generation</button>{/if}
  {#if target.mcpConfig}<button type="button" class="command-action" data-command="mcp" onclick={e => void open("mcp", e.currentTarget)}>MCP servers</button>{/if}
{/if}

<svelte:window onkeydown={outsideEscape} onbeforeunload={unloading} />
<dialog class="panel-window host-settings-window" bind:this={dialog} aria-label={titles[mode]} onkeydown={windowKeys}
  oncancel={event => { event.preventDefault(); close(); }}
  onclose={() => {
    if (dialog.open) return;
    visible = false;
    dock(false);
    if (origin?.isConnected && !document.querySelector("dialog[open]")) origin.focus({ preventScroll: true });
  }}>
  <header>
    <strong>{titles[mode]}</strong>
    <span class="close-hint" aria-hidden="true">Esc</span>
    <button type="button" class="icon" aria-label="Close" title="Close (Esc)" onclick={close}>×</button>
  </header>
  <div class="window-body">
    {#if visible && flow && target}
      {#if mode === "providers"}
        <ProviderManager bind:this={guarded} loginAvailable={false} accountAvailable={target.providerAccount} testAvailable={false}
          {flow} current={target.current} refreshed={target.catalogChanged} />
      {:else if mode === "models" || mode === "aliases"}
        <ModelDefinitions bind:this={guarded} testAvailable={false} initial={mode}
          {flow} current={target.current} refreshed={target.catalogChanged} />
      {:else if mode === "media"}
        <MediaSettings bind:this={guarded} {flow} current={target.current} />
      {:else if mode === "mcp"}
        <McpSettings bind:this={guarded} {flow} current={target.current} testAvailable={false} />
      {/if}
    {/if}
  </div>
</dialog>

<style>
  dialog.panel-window {
    position: fixed;
    margin: 0;
    padding: 0;
    inset: var(--bar-height) 0 var(--panel-bottom, 0px) auto;
    inline-size: var(--window-width);
    block-size: auto;
    max-block-size: none;
    background: var(--panel);
    color: var(--fg);
    border: 0;
    border-inline-start: 3px solid var(--accent);
    font: inherit;
    z-index: 4;
  }
  dialog.panel-window[open] { display: flex; flex-direction: column; }
  .window-body {
    flex: 1 1 auto;
    min-block-size: 0;
    overflow: auto;
    overscroll-behavior: contain;
    padding: 12px;
    display: grid;
    gap: 12px;
    align-content: start;
  }
  @media (width < 936px) {
    dialog.panel-window {
      inset: var(--bar-height) 0 var(--panel-bottom, 0px) 0;
      inline-size: auto;
      border-inline-start: 0;
    }
  }
  header {
    display: flex;
    align-items: center;
    gap: 1ch;
    background: var(--band);
    min-block-size: var(--row-h);
    padding-inline: 12px 0;
    flex: none;
  }
  header strong {
    flex: 1;
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .close-hint { color: var(--muted); font-size: var(--fs-xs); }
  header button { min-inline-size: var(--row-h); min-block-size: var(--row-h); }
  dialog.panel-window.panel-window .window-body :global(button.primary) { background: var(--accent); color: var(--on-accent); font-weight: 700; }
  dialog.panel-window.panel-window .window-body :global(button.primary:not(:disabled):hover) { background: color-mix(in srgb, var(--accent) 82%, var(--fg)); }
  dialog.panel-window.panel-window .window-body :global(nav > button) { flex: none; }
  dialog.panel-window.panel-window .window-body :global(nav.editor-actions) {
    position: sticky;
    inset-block-end: -12px;
    z-index: 1;
    background: var(--panel);
    padding-block: 0.55rem;
    border-block-start: 1px solid var(--line);
  }
</style>

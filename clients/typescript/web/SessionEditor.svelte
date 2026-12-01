<script lang="ts">
  import { tick } from "svelte";
  import type { AtmanClient, Dtos } from "../src/index.ts";

  type Mode = Dtos["SessionDirectoryChange"]["kind"];
  type Target = { id: string; api: AtmanClient; signal: AbortSignal; autoName: boolean; instance: string | undefined };
  type View = Dtos["SessionView"];
  let { canDelete, installed }: {
    canDelete: (id: string) => boolean;
    installed: (source: AtmanClient, result: Dtos["EditSessionResponse"]) => void;
  } = $props();
  let dialog: HTMLDialogElement;
  let input = $state<HTMLInputElement>();
  let target = $state.raw<Target>();
  let view = $state.raw<View>();
  let mode = $state<Mode>("rename");
  let name = $state("");
  let path = $state("");
  let label = $state("");
  let projects = $state.raw<readonly string[]>([]);
  let busy = $state(false);
  let naming = $state(false);
  let protectedSession = $state(false);
  let error = $state("");
  let generation = 0;
  const modes: readonly [Mode, string][] = [["rename", "Rename"], ["move", "Move"], ["delete", "Delete"]];

  export function show(source: Target, title: string, action: Mode, paths: readonly string[], generate = false): void {
    target = source;
    label = title;
    mode = action;
    projects = paths;
    view = undefined;
    protectedSession = !canDelete(source.id);
    if (!dialog.open) dialog.showModal();
    void read(source, generate);
  }

  export function dismiss(): void {
    generation++;
    target = undefined;
    dialog?.close();
  }

  async function read(source: Target, generate = false): Promise<void> {
    const current = ++generation;
    view = undefined;
    naming = false;
    busy = true;
    error = "";
    try {
      const { result } = await source.api.session(source.id).open({ signal: source.signal });
      if (current !== generation || source.signal.aborted) return;
      view = result;
      name = result.title ?? "";
      path = result.project_root ?? "";
      label = result.title || source.id.slice(0, 8);
      if (!generate) { busy = false; await focusField(); }
    } catch (cause) {
      if (current === generation && !source.signal.aborted) error = String(cause instanceof Error ? cause.message : cause);
    } finally {
      if (current === generation) busy = false;
    }
    if (generate && current === generation && view && source.autoName) await apply(true);
  }

  async function focusField(): Promise<void> {
    await tick();
    if (!dialog.open) return;
    input?.focus();
    input?.select();
  }

  function select(next: Mode): void {
    mode = next;
    protectedSession = !target || !canDelete(target.id);
    error = "";
    void focusField();
  }

  async function apply(generate = false): Promise<void> {
    const source = target;
    if (!view || !source || busy || source.signal.aborted) return;
    const instance = source.instance ?? view.default_flow;
    if (generate && (mode !== "rename" || !source.autoName || !instance)) return;
    protectedSession = !canDelete(source.id);
    if (mode === "delete" && protectedSession) return;
    const change: Dtos["SessionDirectoryChange"] = mode === "rename" ? { kind: mode, title: name.trim() || null }
      : mode === "move" ? { kind: mode, project_root: path.trim() || null } : { kind: mode };
    const current = ++generation;
    naming = generate;
    busy = true;
    error = "";
    try {
      const session = source.api.session(source.id);
      const options = {signal: source.signal};
      const result = generate && instance ? await session.flow(instance).autoNameSession(view.catalog, options)
        : await session.edit(view.catalog, change, options);
      if (source.signal.aborted) return;
      installed(source.api, result);
      if (current === generation) dismiss();
    } catch (cause) {
      if (current === generation && !source.signal.aborted) error = (cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (current === generation) busy = false;
    }
  }
</script>

<dialog bind:this={dialog} aria-labelledby="session-editor-heading" onclose={() => { if (!dialog.open) dismiss(); }}>
  <form class="dialog-form" onsubmit={event => {event.preventDefault(); void apply();}}>
    <div class="dialog-heading">
      <h2 id="session-editor-heading">{label}</h2>
      <button type="button" class="icon" aria-label="Close Session actions" onclick={dismiss}>×</button>
    </div>
    <nav aria-label="Session actions">
      {#each modes as [kind, title]}
        <button type="button" aria-pressed={mode === kind} disabled={busy} onclick={() => select(kind)}>{title}</button>
      {/each}
    </nav>
    {#if view}
      {#if mode === "rename"}
        <label>Session name<input bind:this={input} bind:value={name} disabled={busy} maxlength="4096" placeholder="Untitled session" /></label>
      {:else if mode === "move"}
        <label>Project directory<input bind:this={input} bind:value={path} list="session-project-paths" placeholder="No project" /></label>
        <datalist id="session-project-paths">{#each projects as root}<option value={root}></option>{/each}</datalist>
        <p class="dialog-copy">Future Flows use this project. Existing Flows keep their workspace. Clear the path to detach the Session.</p>
      {:else if protectedSession}
        <p class="dialog-copy">Close this Session in the workbench before deleting it.</p>
      {:else}
        <p class="dialog-copy">Permanently delete this Session, its {view.flow_count} {view.flow_count === 1 ? "Flow" : "Flows"} and their history?</p>
        <code>{view.session_id}</code>
      {/if}
    {/if}
    {#if busy}<p role="status"><span class="loading-mark"></span> {naming ? "Generating a Session name…" : view ? "Saving…" : "Reading Session…"}</p>{/if}
    {#if error}<p class="dialog-error" role="alert">{error}</p>{/if}
    <footer>
      {#if error && target}<button type="button" disabled={busy} onclick={() => target && read(target)}>Reload Session</button>{/if}
      {#if view}
        {#if mode === "rename" && target?.autoName && (target.instance || view.default_flow)}
          <button type="button" disabled={busy} title="Generate a name from the Flow’s goal and recent messages and save it to this Session" onclick={() => apply(true)}>Generate and rename</button>
        {/if}
        <button class:danger={mode === "delete"} type="submit" disabled={busy || (mode === "delete" ? protectedSession :
          mode === "rename" ? (name.trim() || null) === (view.title ?? null) : (path.trim() || null) === (view.project_root ?? null))}>
          {mode === "rename" ? "Save name" : mode === "move" ? (path.trim() ? "Move Session" : "Detach Session") : "Permanently delete"}
        </button>
      {/if}
    </footer>
  </form>
</dialog>

<style>
  nav, footer { display: flex; flex-wrap: wrap; gap: .4rem; }
  nav button[aria-pressed="true"] { color: var(--accent); border-color: var(--accent); }
  h2, code { overflow-wrap: anywhere; }
  footer { justify-content: flex-end; }
  .danger { color: var(--danger); }
</style>

<script lang="ts">
  import { tick } from "svelte";
  import type { AtmanClient, Dtos } from "../src/index.ts";

  type Mode = "rename" | "move" | "delete";
  type Target = { id: string; api: AtmanClient; signal: AbortSignal; autoName: boolean; instance: string | undefined; original?: boolean; continuation?: string };
  type View = Dtos["SessionView"];
  let { canDelete, installed, originalEdited }: {
    canDelete: (id: string) => boolean;
    originalEdited: (source: AtmanClient) => void;
    installed: (source: AtmanClient, result: Dtos["EditSessionResponse"]) => void;
  } = $props();
  let dialog: HTMLDialogElement;
  let input = $state<HTMLInputElement>();
  let target = $state.raw<Target>();
  let view = $state.raw<View>();
  let original = $state.raw<Dtos["OriginalHistoryReview"]>();
  let stopped = $state(false);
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
    protectedSession = !source.original && !canDelete(source.id);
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
    original = undefined;
    stopped = false;
    naming = false;
    busy = true;
    error = "";
    try {
      if (source.original) {
        const result = source.continuation
          ? (await source.api.continuationOrigin(source.continuation, true, {signal:source.signal})).removal
          : await source.api.reviewOriginalHistory(source.id, mode === "delete", {signal:source.signal});
        if (!result || result.session !== source.id) throw new Error("The original Session changed. Reopen its removal review.");
        if (current !== generation || source.signal.aborted) return;
        original = result;
        name = result.title ?? "";
        label = result.title || source.id.slice(0, 8);
        busy = false;
        await focusField();
        return;
      }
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
    if (mode === next) return;
    mode = next;
    if (target?.original) { void read(target); return; }
    protectedSession = !target || !canDelete(target.id);
    error = "";
    void focusField();
  }

  async function apply(generate = false): Promise<void> {
    const source = target;
    if (!source || busy || source.signal.aborted) return;
    if (source.original) {
      const review = original;
      if (!review || (mode === "delete" && (!stopped || !review.removal_digest))) return;
      const change: Dtos["OriginalHistoryChange"] = mode === "rename"
        ? {kind:"rename", expected_title:review.title ?? null, title:name.trim() || null}
        : {kind:"delete", digest:review.removal_digest!, old_executor_stopped:stopped};
      const current = ++generation;
      busy = true;
      error = "";
      try {
        await source.api.editOriginalHistory(review, change, {signal:source.signal});
        if (source.signal.aborted) return;
        originalEdited(source.api);
        if (current === generation) dismiss();
      } catch (cause) {
        if (current === generation && !source.signal.aborted) error = cause instanceof Error ? cause.message : String(cause);
      } finally { if (current === generation) busy = false; }
      return;
    }
    if (!view) return;
    const instance = source.instance ?? view.default_flow;
    if (generate && (mode !== "rename" || !source.autoName || !instance)) return;
    protectedSession = !source.original && !canDelete(source.id);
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
      {#each modes.filter(([kind]) => target?.continuation ? kind === "delete" : !target?.original || kind !== "move") as [kind, title]}
        <button type="button" aria-pressed={mode === kind} disabled={busy || (original?.cleanup_pending && kind !== "delete")} onclick={() => select(kind)}>{title}</button>
      {/each}
    </nav>
    {#if original || view}
      {#if mode === "rename"}
        <label>Session name<input bind:this={input} bind:value={name} disabled={busy} maxlength="4096" placeholder="Untitled session" /></label>
      {:else if mode === "move"}
        <label>Project directory<input bind:this={input} bind:value={path} list="session-project-paths" placeholder="No project" /></label>
        <datalist id="session-project-paths">{#each projects as root}<option value={root}></option>{/each}</datalist>
        <p class="dialog-copy">Future Flows use this project. Existing Flows keep their workspace. Clear the path to detach the Session.</p>
      {:else if original}
        <p class="dialog-copy">{original.cleanup_pending ? "Finish removing the reviewed original history directory." : "Permanently delete this original Session log, its metadata and its stored outputs? Independent archives and continuations keep their history."}</p>
        <code>{original.session}</code>
        <label class="confirm-stopped"><input type="checkbox" bind:checked={stopped} disabled={busy}/> The old executor for this Session has stopped.</label>
      {:else if protectedSession}
        <p class="dialog-copy">Close this Session in the workbench before deleting it.</p>
      {:else if view}
        <p class="dialog-copy">Permanently delete this Session, its {view.flow_count} {view.flow_count === 1 ? "Flow" : "Flows"} and their history?</p>
        <code>{view.session_id}</code>
      {/if}
    {/if}
    {#if busy}<p role="status"><span class="loading-mark"></span> {naming ? "Generating a Session name…" : original || view ? "Saving…" : "Reading Session…"}</p>{/if}
    {#if error}<p class="dialog-error" role="alert">{error}</p>{/if}
    <footer>
      {#if error && target}<button type="button" disabled={busy} onclick={() => target && read(target)}>Reload Session</button>{/if}
      {#if original || view}
        {#if view && mode === "rename" && target?.autoName && (target.instance || view.default_flow)}
          <button type="button" disabled={busy} title="Generate a name from the Flow’s goal and recent messages and save it to this Session" onclick={() => apply(true)}>Generate and rename</button>
        {/if}
        <button class:danger={mode === "delete"} type="submit" disabled={busy || (mode === "delete" ? (original ? !stopped : protectedSession) :
          mode === "rename" ? (name.trim() || null) === (view?.title ?? original?.title ?? null) : (path.trim() || null) === (view?.project_root ?? null))}>
          {mode === "rename" ? "Save name" : mode === "move" ? (path.trim() ? "Move Session" : "Detach Session") : original?.cleanup_pending ? "Finish cleanup" : "Permanently delete"}
        </button>
      {/if}
    </footer>
  </form>
</dialog>

<style>
  nav, footer { display: flex; flex-wrap: wrap; gap: .4rem; }
  nav button[aria-pressed="true"] { color: var(--accent); background: var(--tab-on); border-inline-start: 2px solid var(--accent); }
  h2, code { overflow-wrap: anywhere; }
  footer { justify-content: flex-end; }
  .confirm-stopped { display:flex; align-items:center; gap:1ch; }
  .confirm-stopped input { width:auto; }
  .danger { color: var(--danger); }
</style>

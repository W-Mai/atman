<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import { changed, saveShortcut } from "./edit-guard.ts";
  import LeaveReview from "./LeaveReview.svelte";
  import SessionPick from "./SessionPick.svelte";
  import FlowPick from "./FlowPick.svelte";
  import { useNames } from "./names.ts";
  import { expiryAfter, expiryPresets } from "./expiry.ts";
  const names = useNames();
  let form: HTMLFormElement;
  // The button that opened the editor is gone by now, which would leave the focus on the page: start on the first field.
  onMount(() => form.querySelector<HTMLElement>("select, input, textarea")?.focus());

  let { flow, expected, processes, current, dismiss, saved }: {
    flow: FlowClient;
    expected: Dtos["WatcherDefinition"] | undefined;
    processes: readonly Dtos["WatcherProcessChoice"][];
    current: () => boolean;
    dismiss: () => void;
    saved: () => void;
  } = $props();

  const original = untrack(() => expected?.source);
  const anchor = untrack(() => flow.address);
  const initialFilter = original?.kind === "flow" ? original.filter : undefined;
  let kind = $state<Dtos["WatcherSource"]["kind"]>(original?.kind ?? "flow");
  let session = $state(original?.kind === "flow" ? original.source.session_id : anchor.session_id);
  let instance = $state(original?.kind === "flow" ? original.source.instance_id : anchor.instance_id);
  let filter = $state<Dtos["WatchEventRule"]["kind"]>(initialFilter?.kind ?? "final_answers");
  let text = $state(initialFilter?.kind === "answer_contains" ? initialFilter.text : "");
  let turn = $state((initialFilter?.kind === "turn_completed" || initialFilter?.kind === "answers_except_turn") ? initialFilter.turn ?? "" : "");
  let process = $state(original?.kind === "process" ? original.source.incarnation : "");
  let pattern = $state(original?.kind === "process" ? original.pattern : "");
  let once = $state(untrack(() => expected?.once ?? false));
  let expires = $state(untrack(() => expected?.expires_at ?? ""));
  let busy = $state(false);
  let problem = $state("");
  let previous: { key: string; id: string } | undefined;
  const fields = () => ({ kind, session, instance, filter, text, turn, process, pattern, once, expires });
  let snapshot = fields();
  let leaving = $state<() => void>();
  /** Run `then` now, or after the user decides what to do with unsaved edits. */
  export function leave(then: () => void) {
    if (changed(snapshot, fields())) leaving = then; else then();
  }
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await submit()) then?.();
  }

  function flowRule(): Dtos["WatchEventRule"] {
    switch (filter) {
      case "answer_contains": return { kind: filter, text };
      case "answers_except_turn": return { kind: filter, turn: turn.trim() };
      case "turn_completed": return { kind: filter, turn: turn.trim() || null };
      default: return { kind: filter };
    }
  }

  async function submit(): Promise<boolean> {
    if (busy || !current()) return false;
    const selected = processes.find(choice => choice.source.incarnation === process);
    if (kind === "flow" && (!session || !instance)) {
      problem = "Choose the Session and Flow to observe.";
      return false;
    }
    if (kind === "process" && !selected) {
      problem = "Choose the currently available process to observe.";
      return false;
    }
    const source: Dtos["WatcherSource"] = selected && kind === "process"
      ? {kind: "process", source: selected.source, pattern}
      : {kind: "flow", source: {session_id: session.trim(), instance_id: instance.trim()}, filter: flowRule()};
    const draft = { once, expires_at: expires.trim() || null, source };
    const key = JSON.stringify(draft);
    if (previous?.key !== key) previous = { id: crypto.randomUUID(), key };
    busy = true;
    problem = "";
    try {
      await flow.saveWatcher({ expected: expected ?? null, replacement: { ...draft, id: previous.id } });
      if (current()) saved();
      return true;
    } catch (error) {
      if (current()) problem = error instanceof Error ? error.message : "Could not save watcher.";
      return false;
    } finally {
      busy = false;
    }
  }
</script>

{#if leaving}<LeaveReview what="this watcher" {busy} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; snapshot = fields(); then?.(); }} cancel={() => leaving = undefined}/>{/if}
<form bind:this={form} use:saveShortcut onsubmit={e => { e.preventDefault(); void submit(); }} aria-label={expected ? "Edit watcher" : "New watcher"}>
  <fieldset disabled={busy}>
    <legend>{expected ? "Edit watcher" : "New watcher"}</legend>
    <label>Source <select bind:value={kind}><option value="flow">Flow events</option><option value="process">Process output</option></select></label>
    {#if kind === "flow"}
      {#if names.enabled}
        <SessionPick label="Source Session" bind:value={session} disabled={busy}/>
        <FlowPick label="Source Flow" {session} bind:value={instance} disabled={busy}/>
      {:else}
        <label>Source Session <input bind:value={session} maxlength="36" required /></label>
        <label>Source Flow <input bind:value={instance} maxlength="36" required /></label>
      {/if}
      <label>Event
        <select bind:value={filter}>
          <option value="final_answers">Final answers</option>
          <option value="answer_contains">Answer contains</option>
          <option value="answers_except_turn">Answers except turn</option>
          <option value="turn_completed">Turn completed</option>
          <option value="instance_closed">Flow closed</option>
        </select>
      </label>
      {#if filter === "answer_contains"}<label>Text <input bind:value={text} required /></label>{/if}
      {#if filter === "answers_except_turn" || filter === "turn_completed"}
        <label>Turn ID <input bind:value={turn} maxlength="36" required={filter === "answers_except_turn"} placeholder={filter === "turn_completed" ? "Any turn" : ""}/></label>
      {/if}
    {:else}
      <label>Process
        <select bind:value={process} required>
          <option value="">Select a process</option>
          {#each processes as choice (choice.source.incarnation)}
            <option value={choice.source.incarnation}>{choice.label} · {choice.source.handle}</option>
          {/each}
        </select>
      </label>
      {#if !processes.length}<p>This Flow has no live Bash or Terminal sources.</p>{/if}
      <label>Pattern <input bind:value={pattern} required /></label>
    {/if}
    <div class="presets" role="group" aria-label="Expiry">
      <span>Expires</span>
      {#each expiryPresets as preset}
        <button type="button" class="tab" aria-pressed={preset.ms === 0 && !expires.trim()} onclick={() => expires = expiryAfter(preset.ms)}>{preset.ms === 0 ? preset.label : "+ " + preset.label}</button>
      {/each}
    </div>
    <label>Expires at <input bind:value={expires} placeholder="None, or an RFC 3339 timestamp" /></label>
    <label class="check"><input type="checkbox" bind:checked={once} /> Stop after first match</label>
    <div class="actions">
      <button type="submit">{busy ? "Saving…" : "Save watcher"}</button>
      <button type="button" onclick={() => leave(dismiss)}>Cancel</button>
    </div>
  </fieldset>
  {#if problem}<p role="alert">{problem}</p>{/if}
</form>

<style>
  fieldset { display: grid; gap: .6lh; min-inline-size: 0; border: 1px solid var(--line); }
  label { display: grid; gap: .25lh; }
  .check { display: flex; gap: 1ch; }
  .actions { display: flex; gap: 1ch; }
  .presets { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; }
</style>

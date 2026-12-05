<script lang="ts">
  import { onMount } from "svelte";
  import { leaveChoice } from "./edit-guard.ts";

  let { what, busy = false, save, discard, cancel }: {
    what: string;
    busy?: boolean;
    save: () => void;
    discard: () => void;
    cancel: () => void;
  } = $props();
  let saveButton = $state<HTMLButtonElement>();
  onMount(() => saveButton?.focus());

  function keys(event: KeyboardEvent) {
    if (event.isComposing || busy) return;
    const choice = leaveChoice(event.key, { ctrl: event.ctrlKey, meta: event.metaKey, alt: event.altKey });
    if (!choice) return;
    event.preventDefault();
    event.stopPropagation();
    if (choice === "save") save(); else if (choice === "discard") discard(); else cancel();
  }
</script>

<div class="leave" role="alertdialog" aria-label="Unsaved changes" tabindex="-1" onkeydown={keys}>
  <p><span class="state-warn" aria-hidden="true">◇</span> Unsaved changes in {what}.</p>
  <div class="actions">
    <button type="button" class="primary" bind:this={saveButton} disabled={busy} onclick={save}>[s] Save</button>
    <button type="button" disabled={busy} onclick={discard}>[d] Discard</button>
    <button type="button" disabled={busy} onclick={cancel}>[Esc] Cancel</button>
  </div>
</div>

<style>
  .leave { background: var(--panel); border-inline-start: 3px solid var(--warn); padding: 12px; margin-block: 12px; display: grid; gap: 12px; }
  p { margin: 0; }
  .actions { display: flex; flex-wrap: wrap; gap: 12px; }
</style>

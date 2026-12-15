<script lang="ts">
  import { tick } from "svelte";
  import { collectCommands, usable, type Command, type CommandId } from "./command-menu.ts";

  let { shell }: { shell: HTMLElement | undefined } = $props();
  let dialog: HTMLDialogElement;
  let field = $state<HTMLInputElement>();
  let help = $state(false);
  let query = $state("");
  let selected = $state(0);
  let entries = $state.raw<Command[]>([]);
  const matches = $derived(entries.filter(row => (":" + row.id + " " + row.label + " " + row.group + " " + row.shortcut)
    .toLowerCase().includes(query.trim().toLowerCase())));
  const keyboard = [
    ["Enter", "Send draft"], ["Shift Enter / Ctrl J", "Insert newline"], ["↑ / ↓", "Recall earlier input at the draft boundary"],
    ["Ctrl O", "Expand the latest tool"], ["Alt O", "Fold the latest Work"], ["Page Up / Down", "Scroll the expanded quote or conversation"],
    ["F6 / F7", "Move / resize the active window with arrows; Enter saves, Esc restores"], ["F10", "Maximize or restore window"],
    ["Ctrl Enter", "Move the active saved Flow into the main view"], ["Tab at paste", "Expand pasted text"], ["↑ / ↓ · Tab / Enter", "Select and insert a command from the composer suggestions"],
    ["Ctrl End", "Follow latest"], ["F4", "Expand attached quote"], ["Ctrl U", "Remove quote or last image"],
    ["Shift Tab", "Focus the input queue"], ["↑ / ↓ · Ctrl ↑ / ↓", "Select or move a queued input"], ["E / I / Delete", "Edit, change delivery or cancel the selected input"],
    ["Ctrl G / B / R", "Prefix the draft with !nudge, !course-correct or !redirect"], ["Ctrl X", "Stop the focused turn when the composer has no selection"],
    ["Ctrl T", "Cycle reasoning"], ["Ctrl A / E", "Start / end of draft"], ["Ctrl W / Alt Backspace", "Delete previous word"], ["Ctrl H", "Backspace"], ["Esc", "Close the front panel"],
  ];
  export async function open(asHelp = false) {
    if (!shell || document.querySelector("dialog[open]:not(.panel-window)")) return;
    entries = collectCommands(shell).sort((a,b) => a.group.localeCompare(b.group) || a.label.localeCompare(b.label));
    help = asHelp; query = ""; selected = 0;
    dialog.showModal(); await tick();
    if (dialog.open && !help) field?.focus();
  }
  export function activate(id: CommandId): boolean {
    if (!shell) return false;
    const entry = collectCommands(shell).find(row => row.id === id);
    if (!entry) return false;
    entry.control.click();
    return true;
  }
  function run(entry?: Command) {
    if (!shell || !entry) return;
    dialog.close();
    if (usable(shell, entry.control)) entry.control.click();
  }
  function key(event: KeyboardEvent) {
    if (help || event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter" && event.target === field) { event.preventDefault(); run(matches[selected]); return; }
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : event.key === "PageDown" ? 8 : event.key === "PageUp" ? -8 : 0;
    if (!step) return;
    event.preventDefault();
    selected = Math.max(0, Math.min(matches.length-1, selected + step));
    void tick().then(() => dialog.querySelector("[aria-current=true]")?.scrollIntoView({block:"nearest"}));
  }
</script>

<dialog bind:this={dialog} aria-label={help ? "Keybindings" : "Command palette"} onkeydown={key}>
  <header><strong>{help ? "Keybindings" : "Command palette"}</strong><button aria-label="Close" onclick={() => dialog.close()}>×</button></header>
  {#if help}
    <dl><dt><kbd>Ctrl P</kbd></dt><dd>Command palette</dd>
      {#each entries.filter(entry => entry.shortcut) as entry}<dt><kbd>{entry.shortcut}</kbd></dt><dd>{entry.label}</dd>{/each}
      {#each keyboard as [binding, label]}<dt><kbd>{binding}</kbd></dt><dd>{label}</dd>{/each}
    </dl>
  {:else}
    <input bind:this={field} aria-label="Find a command" placeholder="Find a command…" bind:value={query} oninput={() => selected = 0} />
    <div class="choices">
      {#each matches as row, index (row.id)}
        {#if !index || matches[index - 1]?.group !== row.group}<h3>{row.group}</h3>{/if}
        <button aria-current={selected === index} onpointermove={() => selected = index} onfocus={() => selected = index} onclick={() => run(row)}>
          <span>{row.label}</span><small>{row.shortcut || ":" + row.id}</small>
        </button>
      {:else}<p>No matching commands.</p>{/each}
    </div>
  {/if}
</dialog>
<style>
  dialog { width: min(55ch,95vw); max-height: 80dvh; padding: 1lh 2ch; background: var(--bg); border: 1px solid var(--console-border); color: var(--fg); font: var(--fs)/1.5 var(--atman-mono); }
  dialog[open] { display: flex; flex-direction: column; overflow: hidden; }
  header, .choices button { display: flex; justify-content: space-between; align-items: baseline; gap: 2ch; flex: none; }
  input { width: 100%; margin: .55lh 0; flex: none; }
  .choices { flex: 1 1 auto; min-height: 0; max-height: 46dvh; overflow: auto; }
  .choices button { text-align: start; width: 100%; border: 0; padding: .25lh 1ch; background: transparent; color: var(--fg); }
  .choices button[aria-current="true"] { background: var(--work-hover); color: var(--accent); }
  .choices h3 { margin: .5lh 1ch 0; color: var(--muted); font: inherit; font-size: var(--fs-xs); }
  small, kbd { color: var(--work-meta); font: inherit; }
  dl { display: grid; grid-template-columns: auto 1fr; gap: .3lh 2ch; flex: 1 1 auto; min-height: 0; max-height: 58dvh; overflow: auto; margin: .55lh 0 0; } dd { margin: 0; }
</style>

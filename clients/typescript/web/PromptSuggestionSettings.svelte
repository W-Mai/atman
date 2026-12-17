<script lang="ts">
  import { promptSuggestionsEnabled, setPromptSuggestionDisplay } from "./prompt-suggestion-display.ts";
  let dialog: HTMLDialogElement;
  let trigger: HTMLElement | null;
  function open() {
    trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialog.showModal();
    dialog.querySelector<HTMLButtonElement>('[aria-pressed="true"]')?.focus();
  }
  function choose(enabled: boolean) {
    setPromptSuggestionDisplay(enabled);
    dialog.close();
  }
</script>

<button type="button" class="command-action" data-command="prompt-suggestion" onclick={open}>Prompt suggestions</button>
<dialog bind:this={dialog} aria-label="Prompt suggestions" onclose={() => { if (trigger?.isConnected) trigger.focus({preventScroll:true}); }}>
  <header class="dialog-heading"><h2>Prompt suggestions</h2><button type="button" class="icon" aria-label="Close" onclick={() => dialog.close()}>×</button></header>
  <p class="hint">Suggests a next-turn prompt in the focused composer. Press Right Arrow (→) to accept or Esc to dismiss.</p>
  <div class="choices">
    <button aria-pressed={$promptSuggestionsEnabled} onclick={() => choose(true)}><span aria-hidden="true">{$promptSuggestionsEnabled ? "●" : "○"}</span> On</button>
    <button aria-pressed={!$promptSuggestionsEnabled} onclick={() => choose(false)}><span aria-hidden="true">{!$promptSuggestionsEnabled ? "●" : "○"}</span> Off</button>
  </div>
</dialog>
<style>
  .hint { margin: .6lh 0 0; color: var(--muted); font-size: var(--fs-xs); }
  .choices { display:grid; gap:.3lh; margin-top:.8lh; }
  .choices button { text-align:start; padding:.4lh 1ch; }
  [aria-pressed="true"] { color: var(--accent); background: var(--tab-on); border-inline-start: 3px solid var(--accent); }
</style>

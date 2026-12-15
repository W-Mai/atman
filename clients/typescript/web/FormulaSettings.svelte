<script lang="ts">
  import { renderFormulas, setFormulaDisplay } from "./formula-display.ts";
  let dialog: HTMLDialogElement;
  let trigger: HTMLElement | null;
  function open() {
    trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialog.showModal();
    dialog.querySelector<HTMLButtonElement>('[aria-pressed="true"]')?.focus();
  }
  function choose(render: boolean) {
    setFormulaDisplay(render);
    dialog.close();
  }
</script>

<button type="button" class="command-action" data-command="formula" onclick={open}>Formula rendering</button>
<dialog bind:this={dialog} aria-label="Formula rendering" onclose={() => { if (trigger?.isConnected) trigger.focus({preventScroll:true}); }}>
  <header class="dialog-heading"><h2>Formula rendering</h2><button type="button" class="icon" aria-label="Close" onclick={() => dialog.close()}>×</button></header>
  <div class="choices">
    <button aria-pressed={$renderFormulas} onclick={() => choose(true)}><span aria-hidden="true">{$renderFormulas ? "●" : "○"}</span> Rendered</button>
    <button aria-pressed={!$renderFormulas} onclick={() => choose(false)}><span aria-hidden="true">{!$renderFormulas ? "●" : "○"}</span> Raw Markdown</button>
  </div>
</dialog>
<style>
  .choices { display:grid; gap:.3lh; margin-top:1lh; }
  .choices button { text-align:start; padding:.4lh 1ch; }
  [aria-pressed="true"] { color: var(--accent); background: var(--tab-on); border-inline-start: 3px solid var(--accent); }
</style>

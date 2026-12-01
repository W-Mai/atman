<script lang="ts">
  import { tick } from "svelte";
  import type { Row } from "./live-projection.ts";

  let { rows, active }: { rows: readonly Row[]; active: boolean } = $props();
  let dialog: HTMLDialogElement;
  let reading = $state(false);
  let key = $state("");
  let notice = $state("");
  let source: HTMLElement;
  type Entry = { key: string; unit: string; label: string; text: string; kind: string };

  function entries(): Entry[] {
    const result: Entry[] = [];
    for (const row of rows) for (const unit of row.units) {
      for (const [i, part] of unit.parts.entries()) {
        const role = unit.assistantText || row.kind === "final" ? "assistant" : row.kind === "item" && row.item.body.kind === "message" ? row.item.body.role : "user";
        const text = part.kind === "tool_result" ? part.preview : part.kind === "tool_call" ? part.intent || part.name : part.kind === "image" ? "" : part.text;
        if (!text) continue;
        const label = part.kind === "tool_result" ? (part.preview_truncated ? "Tool result · preview" : "Tool result")
          : part.kind === "text" ? role : part.kind.replace("_", " ");
        result.push({key: JSON.stringify([unit.key, i]), unit: unit.key, label, text, kind: part.kind === "text" ? role : part.kind});
      }
    }
    return result;
  }

  const list = $derived(reading ? entries() : []);
  const index = $derived(list.findIndex(entry => entry.key === key));
  const item = $derived(list[index]);
  $effect(() => { if (reading && !active) dialog.close(); });

  export async function open(unit?: string) {
    if (!active || dialog.open) return;
    reading = true;
    notice = "";
    const initial = unit ? list.find(entry => entry.unit === unit) : list.at(-1);
    if (!initial) { reading = false; return; }
    key = initial.key;
    dialog.showModal();
    await tick();
    if (dialog.open) source.focus({preventScroll:true});
  }
  async function copy(value: string) {
    try { await navigator.clipboard.writeText(value); notice = "Copied."; }
    catch { notice = "Clipboard unavailable. Select the text and copy it in your browser."; }
  }
  async function copyLast(kind: string) {
    if (!active) return;
    const last = entries().reverse().find(entry => entry.kind === kind);
    if (!last) { notice = kind === "assistant" ? "No assistant message in the loaded history." : "No tool output in the loaded history."; return; }
    await copy(last.text);
  }
  function step(next: number) {
    const entry = list[Math.min(list.length - 1, Math.max(0, next))];
    if (entry) { key = entry.key; notice = ""; source.scrollTop = 0; }
  }
  function keys(event: KeyboardEvent) {
    if (event.isComposing || event.ctrlKey || event.altKey || event.metaKey || event.shiftKey || event.target !== source) return;
    switch (event.key) {
      case "j": case "ArrowDown": step(index + 1); break;
      case "k": case "ArrowUp": step(index - 1); break;
      case "Home": step(0); break;
      case "End": step(list.length - 1); break;
      case "Enter": if (item) void copy(window.getSelection()?.toString() || item.text); break;
      default: return;
    }
    event.preventDefault();
  }
</script>
<button type="button" data-command="yank" title="Read and copy messages" aria-label="Read and copy messages" onclick={() => open()}>≡</button>
<button type="button" class="command-action" data-command="copy last-message" onclick={() => copyLast("assistant")}>Copy last assistant message</button>
<button type="button" class="command-action" data-command="copy last-tool" onclick={() => copyLast("tool_result")}>Copy last tool preview</button>
{#if notice && !reading}<small role="status">{notice}</small>{/if}
<dialog bind:this={dialog} aria-label="Message reader" onkeydown={keys} onclose={() => { if (dialog.open) return; reading = false; notice = ""; }}>
  <header><strong>Message reader</strong><button aria-label="Close" onclick={() => dialog.close()}>×</button></header>
  {#if item}
    <nav aria-label="Message navigation">
      <button aria-label="Previous message" disabled={index <= 0} onclick={() => step(index - 1)}>↑</button>
      <button aria-label="Next message" disabled={index >= list.length - 1} onclick={() => step(index + 1)}>↓</button>
      <span>{index + 1} / {list.length} · {item.label}</span>
      <button onclick={() => copy(item.text)}>Copy</button>
    </nav>
  {/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex (The reading area receives navigation and copy keys.) -->
  <div class="source" role="region" aria-label="Message text" tabindex="0" bind:this={source}>{item?.text ?? "This message has left the loaded history."}</div>
  <small role="status">{notice}</small>
</dialog>
<style>
  dialog { width: min(86ch,95vw); max-height: 85dvh; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); padding: 1lh 2ch; font: 1rem/1.5 var(--atman-mono); }
  header, nav { display: flex; align-items: center; gap: 1ch; } header { justify-content: space-between; }
  nav { padding-block: .5lh; color: var(--work-meta); } nav span { flex: 1; }
  .source { white-space: pre-wrap; overflow-wrap: anywhere; overflow: auto; max-height: 58dvh; padding: .5lh 1ch; }
  small { color: var(--work-meta); }
</style>

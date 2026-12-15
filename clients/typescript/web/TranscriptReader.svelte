<script lang="ts">
  import { flushSync, onDestroy, tick } from "svelte";
  import AnswerText from "./AnswerText.svelte";
  import { ReaderSelection } from "./reader-selection.ts";
  import type { Part, Row } from "./live-projection.ts";

  import { safePartText } from "./tool-safe.ts";
  import { readArtifactBlob, type ArtifactTargets, type ReadArtifact } from "./tool-output.ts";

  let { rows, active, artifacts }: {
    rows: readonly Row[]; active: boolean; artifacts: {targets: ArtifactTargets; read: ReadArtifact} | undefined;
  } = $props();
  let dialog: HTMLDialogElement;
  let reading = $state(false);
  let key = $state("");
  let notice = $state("");
  let source: HTMLElement = $state()!;
  let selection = $state.raw<ReaderSelection>();
  let raw = $state(false);
  function endSelection() { selection?.close(); selection = undefined; raw = false; }
  onDestroy(endSelection);
  let copying = $state.raw<{controller: AbortController; part: Part; target: string}>();
  function stopCopy() { copying?.controller.abort(); copying = undefined; }
  onDestroy(stopCopy);
  $effect(() => {
    if (copying && (!active || artifacts?.targets.get(copying.part)?.key !== copying.target)) {
      stopCopy(); notice = "";
    }
  });
  type Entry = { part: Part; key: string; unit: string; label: string; text: string; kind: string };

  function entries(): Entry[] {
    const result: Entry[] = [];
    for (const row of rows) {
      if (row.kind === "delivery") continue;
      for (const unit of row.units) {
        for (const [i, part] of unit.parts.entries()) {
          const role = unit.assistantText || row.kind === "final" ? "assistant" : row.kind === "item" && row.item.body.kind === "message" ? row.item.body.role : "user";
          const text = safePartText(part);
          if (!text && !(part.kind === "tool_result" && part.artifact)) continue;
          const label = part.kind === "tool_result" ? (part.preview_truncated ? "Tool result · preview" : "Tool result")
            : part.kind === "text" ? role : part.kind.replace("_", " ");
          result.push({part, key: JSON.stringify([unit.key, i]), unit: unit.key, label, text, kind: part.kind === "text" ? role : part.kind});
        }
      }
    }
    return result;
  }

  const list = $derived(reading ? entries() : []);
  const index = $derived(list.findIndex(entry => entry.key === key));
  const item = $derived(list[index]);
  const formatted = $derived(!raw && item?.kind === "assistant");
  $effect(() => { if (selection && item?.text !== selection.text) endSelection(); });
  $effect(() => { if (reading && !active) dialog.close(); });

  export async function open(unit?: string, part?: number) {
    if (!active || dialog.open) return;
    reading = true;
    raw = false;
    notice = "";
    const initial = unit ? (part === undefined ? list.find(entry => entry.unit === unit)
      : list.find(entry => entry.key === JSON.stringify([unit, part]))) : list.at(-1);
    if (!initial) { reading = false; return; }
    key = initial.key;
    dialog.showModal();
    await tick();
    if (dialog.open) source.focus({preventScroll:true});
  }
  async function copy(value: string) {
    stopCopy();
    try { await navigator.clipboard.writeText(value); notice = "Copied."; }
    catch { notice = "Clipboard unavailable. Select the text and copy it in your browser."; }
  }
  async function copyLast(kind: string) {
    if (!active) return;
    const last = entries().reverse().find(entry => entry.kind === kind);
    if (!last) { notice = kind === "assistant" ? "No assistant message in the loaded history." : "No tool output in the loaded history."; return; }
    if (last.part.kind !== "tool_result") { await copy(last.text); return; }
    await copyOutput(last);
  }
  async function copyOutput(entry: Entry) {
    stopCopy();
    const data = artifacts;
    const target = data?.targets.get(entry.part);
    if (!data || !target) {
      if (entry.part.kind === "tool_result" && (entry.part.preview_truncated || entry.part.artifact)) {
        notice = "Only the preview is available."; return;
      }
      await copy(entry.text); return;
    }
    if (!navigator.clipboard) { notice = "Clipboard unavailable."; return; }
    const controller = new AbortController();
    const {signal} = controller;
    copying = {controller, part: entry.part, target: target.key};
    const current = () => active && !signal.aborted && artifacts?.targets.get(entry.part)?.key === target.key;
    notice = "Reading output…";
    let failure = "";
    const contents = readArtifactBlob(data.read, target, signal, message => {
      if (current()) notice = message;
    }).then(blob => {
      if (!current()) throw new DOMException("Cancelled", "AbortError");
      return blob;
    });
    // A denied system clipboard write can settle before its deferred contents.
    void contents.catch(error => { if (error instanceof Error) failure = error.message; });
    try {
      if (typeof ClipboardItem !== "undefined" && navigator.clipboard.write) {
        await navigator.clipboard.write([new ClipboardItem({"text/plain": contents})]);
      } else {
        const text = await (await contents).text();
        if (current()) await navigator.clipboard.writeText(text);
      }
      if (current()) notice = "Copied full tool output.";
    } catch {
      if (current()) notice = failure || "Could not copy the full output.";
    } finally {
      if (copying?.controller === controller) stopCopy();
    }
  }
  function focusSource() { void tick().then(() => { if (dialog.open) source.focus({preventScroll:true}); }); }
  function step(next: number) {
    const entry = list[Math.min(list.length - 1, Math.max(0, next))];
    if (entry) { endSelection(); stopCopy(); key = entry.key; notice = ""; void tick().then(() => { if (dialog.open) { source.scrollTop = 0; source.focus({preventScroll:true}); } }); }
  }
  function select(key: string) {
    if (!item?.text) return;
    if (formatted) { flushSync(() => { raw = true; }); source.focus({preventScroll:true}); }
    selection ??= ReaderSelection.start(source);
    if (selection) selection.move(key);
    else notice = "Select text with the pointer or your browser’s caret controls.";
  }
  function selectedText() {
    const range = window.getSelection();
    return range && source.contains(range.anchorNode) && source.contains(range.focusNode) ? range.toString() : "";
  }
  function keys(event: KeyboardEvent) {
    if (event.isComposing || event.ctrlKey || event.altKey || event.metaKey || (event.shiftKey && !["G","V"].includes(event.key)) || event.target !== source) return;
    if (["h","l","g","G","v","V","ArrowLeft","ArrowRight"].includes(event.key) ||
        (selection && ["j","k","ArrowDown","ArrowUp","Home","End"].includes(event.key))) {
      event.preventDefault(); select(event.key); return;
    }
    switch (event.key) {
      case "j": case "ArrowDown": step(index + 1); break;
      case "k": case "ArrowUp": step(index - 1); break;
      case "Home": step(0); break;
      case "End": step(list.length - 1); break;
      case "Escape": if (!selection) return; endSelection(); focusSource(); notice = ""; break;
      case "Enter": {
        const text = selectedText() || (selection ? "" : item?.text);
        if (text) void copy(text);
        else notice = "Press V to set an anchor, then move to select text.";
        break;
      }
      default: return;
    }
    event.preventDefault();
  }
</script>
<button type="button" data-command="yank" title="Read and copy messages" aria-label="Read and copy messages" onclick={() => open()}><span aria-hidden="true">≡</span><span class="bar-label">read</span></button>
<button type="button" class="command-action" data-command="copy last-message" onclick={() => copyLast("assistant")}>Copy last assistant message</button>
<button type="button" class="command-action" data-command="copy last-tool" onclick={() => copyLast("tool_result")}>Copy last tool output</button>
{#snippet cancelCopy()}<button type="button" aria-label="Cancel copying output" onclick={() => {stopCopy(); notice = "";}}>×</button>{/snippet}
{#if copying && !reading}{@render cancelCopy()}{/if}
{#if notice && !reading}<small role="status">{notice}</small>{/if}
<dialog bind:this={dialog} aria-label="Message reader" onkeydown={keys} onclose={() => { if (dialog.open) return; reading = false; endSelection(); stopCopy(); notice = ""; }}>
  <header><strong>Message reader</strong><button aria-label="Close" onclick={() => dialog.close()}>×</button></header>
  {#if item}
    <nav aria-label="Message navigation">
      <button aria-label="Previous message" disabled={index <= 0} onclick={() => step(index - 1)}>↑</button>
      <button aria-label="Next message" disabled={index >= list.length - 1} onclick={() => step(index + 1)}>↓</button>
      <span>{index + 1} / {list.length} · {item.label}</span>
      <button disabled={!item.text} aria-pressed={!!selection} title="Select text with H/J/K/L or arrows. V sets the anchor." onclick={() => { source.focus(); if (selection) endSelection(); else select("v"); }}>Select text</button>
      {#if item.kind === "assistant"}
        <button type="button" aria-pressed={raw} onclick={() => { endSelection(); raw = !raw; focusSource(); }}>Raw</button>
      {/if}
      <button onclick={() => copy(item.text)}>{item.part.kind === "tool_result" && (item.part.preview_truncated || item.part.artifact) ? "Copy preview" : "Copy"}</button>
      {#if artifacts?.targets.has(item.part)}<button disabled={!!copying} onclick={() => copyOutput(item)}>Copy full output</button>{/if}
      {#if copying}{@render cancelCopy()}{/if}
    </nav>
  {/if}
  {#if formatted && item}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (The reading area receives navigation and copy keys.) -->
    <div class="source" role="region" aria-label="Message text" tabindex="0" bind:this={source}><AnswerText text={item.text}/></div>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (The reading area receives navigation and copy keys.) -->
    <div class="source" role="region" aria-label="Message text" tabindex="0" bind:this={source} onpointerdown={() => { selection?.close(); selection = undefined; }}>{item?.text ?? "This message has left the loaded history."}</div>
  {/if}
  {#if selection}<small>H J K L or arrows move · G / Shift+G go to start / end · V anchors · Enter copies · Esc cancels</small>{/if}
  <small role="status">{notice}</small>
</dialog>
<style>
  dialog { width: min(86ch,95vw); max-height: 85dvh; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); padding: 1lh 2ch; font: var(--fs)/1.5 var(--atman-mono); }
  header, nav { display: flex; align-items: center; gap: 1ch; } header { justify-content: space-between; }
  nav { flex-wrap: wrap; padding-block: .5lh; color: var(--work-meta); } nav span { flex: 1; }
  nav button[aria-pressed="true"] { color: var(--accent); background: var(--tab-on); }
  .source { position: relative; white-space: pre-wrap; overflow-wrap: anywhere; overflow: auto; max-height: 58dvh; padding: .5lh 1ch; }
  .source:global(.selecting)::after { content: ""; position: absolute; pointer-events: none; left: var(--cursor-x); top: var(--cursor-y); height: var(--cursor-height, 0); width: 2px; background: var(--accent); }
  small { color: var(--work-meta); }
</style>

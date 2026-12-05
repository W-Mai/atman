<script lang="ts">
  import { ReaderSelection } from "./reader-selection.ts";
  import { onDestroy, onMount, tick } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";

  import { press, stopLabel, ARM_MS, type Armed } from "./terminal-stop.ts";

  let { flow, canStop }: { flow: FlowClient; canStop: boolean } = $props();
  let armed = $state.raw<Armed>();
  let armTimer: ReturnType<typeof setTimeout> | undefined;
  let stopping = $state(false);
  let stopped = $state("");

  /** Two presses, as in the terminal UI. The daemon refuses a paired device, so this never offers it there. */
  async function stop() {
    const task = selected?.id;
    if (!task || stopping) return;
    const next = press(armed, task, Date.now());
    armed = next.armed;
    clearTimeout(armTimer);
    if (next.act === "arm") { armTimer = setTimeout(() => { armed = undefined; }, ARM_MS + 50); return; }
    stopping = true; error = ""; stopped = "";
    try {
      const outcome = await flow.stopTerminal(task);
      if (selected?.id !== task) return;
      stopped = outcome === "stopping" ? "Stop requested." : "Already finished.";
      void refresh();
    } catch (e) {
      if (selected?.id === task) error = e instanceof Error ? e.message : "Could not stop the terminal.";
    } finally { stopping = false; }
  }
  let dialog!: HTMLDialogElement;
  let viewport = $state<HTMLDivElement>();
  let cell = $state<HTMLSpanElement>();
  let shown = $state(false);
  let foreground = $state(true);
  let directory = $state.raw<Dtos["TerminalDirectory"]>();
  let offset = $state(0);
  let selected = $state.raw<Dtos["TerminalTask"]>();
  let frame = $state.raw<Dtos["TerminalFrame"]>();
  let lines = $state.raw<NonNullable<Dtos["TerminalFrame"]["lines"]>>([]);
  let top = $state(0);
  let left = $state(0);
  let busy = $state(false);
  let error = $state("");
  let read: AbortController | undefined;
  let returnTo: string | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let fitted = "";
  let maximized = $state(false);
  let selection = $state.raw<ReaderSelection>();
  let notice = $state("");

  function endSelection() {
    selection?.close();
    selection = undefined;
    notice = "";
  }

  function selectText(key: string) {
    if (!viewport) return;
    viewport.focus({preventScroll: true});
    selection ??= ReaderSelection.start(viewport);
    if (selection) selection.move(key);
    else notice = "Select text with the pointer or your browser’s caret controls.";
  }

  async function copySelection() {
    const range = window.getSelection();
    if (!range || !viewport?.contains(range.anchorNode) || !viewport.contains(range.focusNode)) return;
    const text = range.toString();
    const source = selection;
    if (!text) { notice = "Press V to set an anchor, then move to select text."; return; }
    try {
      await navigator.clipboard.writeText(text);
      if (source === selection) { endSelection(); notice = "Copied."; }
    } catch { if (source === selection) notice = "Clipboard unavailable. Use your browser’s copy command."; }
  }

  function keys(event: KeyboardEvent) {
    if (!dialog?.open || !selected || event.defaultPrevented || event.isComposing || event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.key === "F10" && !event.shiftKey) {
      event.preventDefault();
      if (!event.repeat) maximized = !maximized;
      return;
    }
    if (event.key === "Escape" && selection) {
      event.preventDefault();
      endSelection();
      viewport?.focus();
      return;
    }
    if (event.target !== viewport || (event.shiftKey && !["G", "V"].includes(event.key))) return;
    if (event.key === "v" || event.key === "V" ||
        (selection && ["h", "j", "k", "l", "g", "G", "Home", "End", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(event.key))) {
      event.preventDefault(); selectText(event.key);
    } else if (selection && event.key === "Enter") {
      event.preventDefault(); void copySelection();
    }
  }

  const ansi = ["#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5",
    "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff"];
  function color(value: number | null | undefined): string | undefined {
    if (value == null) return;
    if (value >= 0x1000000) return "#" + (value - 0x1000000).toString(16).padStart(6, "0");
    if (value < 16) return ansi[value];
    if (value >= 232) { const v = 8 + (value - 232) * 10; return `rgb(${v} ${v} ${v})`; }
    const levels = [0, 95, 135, 175, 215, 255];
    const n = value - 16;
    return `rgb(${levels[Math.floor(n / 36)]} ${levels[Math.floor(n / 6) % 6]} ${levels[n % 6]})`;
  }

  function retire() {
    clearTimeout(timer);
    read?.abort();
    read = undefined;
    busy = false;
  }
  onDestroy(() => { retire(); endSelection(); clearTimeout(armTimer); });

  export function open() {
    if (dialog.open) return;
    dialog.showModal();
    shown = true;
    directory = undefined;
    list(0);
  }

  function close() {
    retire();
    endSelection();
    maximized = false;
    shown = false;
    selected = undefined;
    frame = undefined;
    lines = [];
  }

  async function list(start: number) {
    retire();
    endSelection();
    maximized = false;
    selected = undefined;
    frame = undefined;
    lines = [];
    if (directory?.offset !== start) directory = undefined;
    offset = start;
    error = "";
    if (!foreground || !shown) return;
    const controller = read = new AbortController();
    busy = true;
    try {
      const result = await flow.terminals(start, { signal: controller.signal });
      if (read !== controller) return;
      if (start > 0 && start >= result.total) return void list(Math.floor(Math.max(0, result.total - 1) / 32) * 32);
      directory = result;
    } catch (e) { if (!controller.signal.aborted) error = e instanceof Error ? e.message : "Could not read terminals."; }
    finally { if (read === controller) busy = false; }
  }

  async function select(task: Dtos["TerminalTask"]) {
    retire();
    returnTo = task.id;
    armed = undefined; stopped = "";
    top = left = 0;
    fitted = "";
    error = "";
    selected = task;
    await tick();
    dialog.querySelector<HTMLButtonElement>(".back")?.focus();
    void refresh();
  }

  async function back() {
    void list(offset);
    await tick();
    (dialog.querySelector<HTMLButtonElement>(`[data-task="${returnTo}"]`) ?? dialog.querySelector<HTMLButtonElement>(".task-row"))?.focus();
  }

  async function refresh() {
    if (!selected || !shown || !foreground) return;
    retire();
    const controller = read = new AbortController();
    const signal = controller.signal;
    const id = selected.id;
    busy = true;
    error = "";
    try {
      let next = await flow.terminalScreen(id, top, left, frame?.revision, { signal });
      if (read !== controller) return;
      if (!next.task.finished && viewport && cell) {
        const unit = cell.getBoundingClientRect();
        const rows = Math.min(64, Math.max(1, Math.floor(viewport.clientHeight / unit.height)));
        const cols = Math.min(160, Math.max(1, Math.floor(viewport.clientWidth / unit.width)));
        const size = `${rows}x${cols}`;
        if (unit.width > 0 && unit.height > 0 && size !== fitted) {
          if (rows !== next.rows || cols !== next.cols) {
            try { await flow.resizeTerminal(id, rows, cols, { signal }); }
            catch (e) {
              // The original child can finish between observation and resize.
              next = await flow.terminalScreen(id, top, left, undefined, { signal });
              if (!next.task.finished) throw e;
            }
            if (read !== controller) return;
            if (!next.task.finished) next = await flow.terminalScreen(id, 0, 0, undefined, { signal });
          }
          fitted = size;
        }
      }
      if (read !== controller) return;
      top = next.top;
      left = next.left;
      if (next.lines) {
        if (selection) { endSelection(); notice = "Terminal screen changed."; }
        lines = next.lines;
      }
      frame = next;
      if (!next.task.finished) timer = setTimeout(refresh, 350);
    } catch (e) {
      if (!signal.aborted) error = e instanceof Error ? e.message : "Could not read terminal screen.";
    } finally { if (read === controller) busy = false; }
  }

  function page(row: number, column: number) {
    endSelection();
    top = row;
    left = column;
    frame = undefined;
    lines = [];
    void refresh();
  }

  onMount(() => {
    const visibility = () => {
      foreground = !document.hidden;
      if (!foreground) retire();
      else if (shown) { if (selected) void refresh(); else void list(offset); }
    };
    visibility();
    document.addEventListener("visibilitychange", visibility);
    return () => document.removeEventListener("visibilitychange", visibility);
  });
</script>

<svelte:window onkeydown={keys} />
<dialog bind:this={dialog} class:watching={!!selected} class:maximized aria-label="Terminals" onclose={close}>
  <header>
    {#if selected}<button type="button" class="back" onclick={back}>‹ Terminals</button>{:else}<h2>Terminals</h2>{/if}
    {#if selected}
      <strong>{selected.label}</strong>
      <button class="expand" title={maximized ? "Restore panel size (F10)" : "Maximize panel (F10)"}
        aria-label={maximized ? "Restore panel size" : "Maximize panel"} aria-pressed={maximized}
        onclick={() => maximized = !maximized}>{maximized ? "▣" : "□"}</button>
    {/if}
    <button class="dismiss" type="button" aria-label="Close terminals" onclick={() => dialog.close()}>×</button>
  </header>
  {#if selected}
    {#if selected.command}<code class="command" title={selected.command}>{selected.command}</code>{/if}
    <div class="screen">
      <span class="unit" aria-hidden="true" bind:this={cell}>0</span>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (The screen accepts selection and scroll keys.) -->
      <div class="grid" bind:this={viewport} role="region" aria-label="Terminal screen" tabindex="0" onpointerdown={endSelection}>{#each lines as row}
        <div class="line">{#each row as run}<span style:width={run.columns + "ch"}
          style:color={color(run.inverse ? run.bg : run.fg) ?? (run.inverse ? "var(--rail)" : undefined)}
          style:background-color={color(run.inverse ? run.fg : run.bg) ?? (run.inverse ? "var(--fg)" : undefined)}
          class:bold={run.bold} class:italic={run.italic} class:underline={run.underline} class:dim={run.dim}>{run.text}</span>{/each}</div>
      {/each}</div>
      {#if !frame && busy}<span class="loading-mark" aria-label="Reading terminal"></span>{/if}
      {#if selection || notice}<small class="screen-note" role="status">{notice || "H J K L or arrows move · V anchors · Enter copies · Esc cancels"}</small>{/if}
    </div>
    <footer>
      {#if frame}
        <span>{frame.exit_code == null ? frame.task.status : `Exited (${frame.exit_code})`}</span>
        <span>{frame.cols} × {frame.rows}</span>
        <button aria-pressed={!!selection} title="Select terminal text (V)" onclick={() => selection ? endSelection() : selectText("v")}>Select text</button>
        {#if canStop && frame && !frame.task.finished}
          <button type="button" class="stop" data-armed={armed?.task === selected.id || undefined} disabled={stopping}
            title="Stop this terminal. Press twice." onclick={stop}>[■] {stopLabel(armed, selected.id, Date.now())}</button>
          <span class="armed-note" role="status" aria-live="polite">{armed?.task === selected.id ? `Press again within ${ARM_MS / 1000} seconds to stop this terminal.` : ""}</span>
        {/if}
        {#if stopped}<span role="status">{stopped}</span>{/if}
        {#if frame.rows > 64 || frame.cols > 160}
          <button aria-label="Previous rows" disabled={top === 0} onclick={() => page(Math.max(0, top - 64), left)}>↑</button>
          <button aria-label="Next rows" disabled={top + 64 >= frame.rows} onclick={() => page(top + 64, left)}>↓</button>
          <button aria-label="Previous columns" disabled={left === 0} onclick={() => page(top, Math.max(0, left - 160))}>←</button>
          <button aria-label="Next columns" disabled={left + 160 >= frame.cols} onclick={() => page(top, left + 160)}>→</button>
        {/if}
      {/if}
      {#if error}<button onclick={refresh}>Retry</button>{/if}
    </footer>
  {:else}
    <div class="tasks" aria-busy={busy}>
      {#each directory?.tasks ?? [] as task (task.id)}
        <button class="task-row" data-task={task.id} onclick={() => select(task)}><strong>{task.label}</strong><span>{task.status}</span></button>
      {:else}
        {#if busy}<span class="loading-mark" aria-label="Reading terminals"></span>
        {:else if !error}<p>No terminals on this Flow.</p>{/if}
      {/each}
    </div>
    <footer>
      {#if directory && directory.total > 32}
        <button disabled={busy || offset === 0} onclick={() => list(Math.max(0, offset - 32))}>Previous</button>
        <span>{offset + 1}–{offset + directory.tasks.length} / {directory.total}</span>
        <button disabled={busy || offset + 32 >= directory.total} onclick={() => list(offset + 32)}>Next</button>
      {/if}
      <button disabled={busy} onclick={() => list(offset)}>Refresh</button>
    </footer>
  {/if}
  {#if error}<p class="dialog-error" role="status">{error}</p>{/if}
</dialog>

<style>
  dialog { padding: .85rem; }
  dialog[open] { display: flex; flex-direction: column; gap: .6rem; }
  dialog.watching { width: min(82ch, calc(100vw - 2rem)); height: min(33rem, 82dvh); max-width: calc(100vw - 1rem); max-height: 92dvh; min-width: min(20rem, 88vw); min-height: 12rem; resize: both; overflow: auto; }
  dialog.maximized { width: calc(100vw - 1rem) !important; height: calc(100dvh - 1rem) !important; max-height: calc(100dvh - 1rem); resize: none; }
  header, footer, .task-row { display: flex; align-items: center; gap: .65rem; }
  h2, p { margin: 0; }
  header strong, .command, .task-row strong { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .expand, header > .dismiss:only-of-type { margin-inline-start: auto; }
  .expand + .dismiss { margin-inline-start: 0; }
  .screen-note { position: absolute; inset: auto .25rem .25rem auto; padding: .15rem .5rem; background: var(--surface); color: var(--muted); pointer-events: none; }
  .command, footer, .task-row span { font-size: var(--fs-xs); color: var(--muted); }
  .tasks { max-height: 56dvh; overflow: auto; }
  .tasks p { color: var(--muted); margin: .65rem 0; }
  .task-row { width: 100%; text-align: start; justify-content: space-between; }
  .screen { position: relative; flex: 1; min-height: 0; overflow: auto; background: var(--rail); color: var(--fg); font: var(--fs-xs)/1.35 var(--atman-mono); font-variant-ligatures: none; }
  .grid { position: relative; width: 100%; height: 100%; overflow: auto; overscroll-behavior: contain; }
  .grid:global(.selecting)::after { content: ""; position: absolute; pointer-events: none; left: var(--cursor-x); top: var(--cursor-y); height: var(--cursor-height, 0); width: 2px; background: var(--accent); }
  .screen > :global(.loading-mark) { position: absolute; inset: 0 auto auto 0; }
  .line { display: flex; width: max-content; min-height: 1lh; }
  .line span { flex: none; white-space: pre; }
  .unit { position: absolute; visibility: hidden; width: 1ch; height: 1lh; }
  .stop[data-armed] { color: var(--danger); border-color: var(--danger); }
  .armed-note { color: var(--danger); }
  .italic { font-style: italic; } .bold { font-weight: bold; } .underline { text-decoration: underline; } .dim { opacity: .64; }
</style>

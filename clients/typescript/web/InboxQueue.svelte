<script lang="ts">
  import { flushSync, tick } from "svelte";
  import { cursorId } from "../src/index.ts";
  import type { Dtos } from "../src/index.ts";
  import { inboxLane } from "./inbox.ts";
  import type { InboxAction, InboxItem, InboxPage, InboxView } from "./inbox.ts";

  let { view, dispatch, returnToDraft }: { view: InboxView; returnToDraft: () => void; dispatch: (action: InboxAction) => void } = $props();
  type Change = Dtos["FlowInboxChange"];
  let expanded = $state(true);
  let editor = $state<HTMLTextAreaElement>();
  let editing = $state<{ id: string; revision: string; text: string }>();
  let header: HTMLButtonElement | undefined;
  let trigger: HTMLButtonElement | undefined;
  let list = $state<HTMLUListElement>();
  let selected: string | undefined;
  const rows = () => Array.from(list?.querySelectorAll<HTMLButtonElement>("button[data-queue-row]") ?? []);
  export function ownsFocus(): boolean { return !!header?.closest("section")?.contains(document.activeElement); }
  export function focusRows(): boolean {
    if (!view.page?.items.length) return false;
    flushSync(() => { expanded = true; });
    const visible = rows();
    const row = visible.find(button => button.dataset.queueRow === selected) ?? visible[0];
    row?.focus();
    return !!row;
  }

  // Receipts can replace the editor or remove a row while it owns keyboard focus.
  $effect.pre(() => {
    const page = view.page;
    const active = document.activeElement;
    if (!list || !active || !list.contains(active)) return;
    const visible = rows();
    const index = visible.findIndex(row => row.closest("li")?.contains(active));
    if (index < 0) return;
    const id = visible[index]?.dataset.queueRow;
    void tick().then(() => {
      if (document.activeElement !== document.body) return;
      if (!header?.isConnected) return;
      const next = rows();
      const row = next.find(button => button.dataset.queueRow === id) ?? next[Math.min(index, next.length - 1)];
      if (page && row) row.focus();
      else returnToDraft();
    });
  });

  function rowKey(event: KeyboardEvent & {currentTarget: HTMLButtonElement}, index: number) {
    if (event.isComposing || event.keyCode === 229 || event.metaKey || event.altKey || (event.shiftKey && event.key !== "Tab")) return;
    const buttons = rows();
    const step = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
    if (step && !event.ctrlKey) {
      event.preventDefault();
      buttons[Math.max(0, Math.min(index + step, buttons.length - 1))]?.focus();
      return;
    }
    if (!event.ctrlKey && (event.key === "Tab" || event.key === "Escape")) {
      event.preventDefault();
      event.stopPropagation();
      returnToDraft();
      return;
    }
    if (!event.ctrlKey && (event.key === "PageDown" || event.key === "PageUp")) {
      event.preventDefault();
      const page = view.page;
      const next = (page?.offset ?? 0) + (event.key === "PageDown" ? 16 : -16);
      if (page && next >= 0 && next < page.total) dispatch({kind: "page", offset: next});
      return;
    }
    const key = (event.ctrlKey ? "Ctrl+" : "") + event.key;
    const shortcuts: Record<string, string> = {
      Enter: "edit", e: "edit", i: "insert", Delete: "cancel", Backspace: "cancel",
      "Ctrl+ArrowUp": "earlier", "Ctrl+ArrowDown": "later",
    };
    const action = shortcuts[key];
    if (action) {
      event.preventDefault();
      if (!event.repeat) event.currentTarget.closest("li")?.querySelector<HTMLButtonElement>(`button[data-queue-action="${action}"]`)?.click();
    }
  }
  const encoder = new TextEncoder();
  const current = (item: InboxItem) => editing?.id === item.id && editing.revision === revision(item);
  // The wire receipt supplies the full identity; the component does not infer it from row order.
  const revision = ({ revision }: InboxItem): string => cursorId(revision);

  function act(page: InboxPage, item: InboxItem, change: Change): void {
    dispatch({ kind: "edit", page, item, change });
  }

  async function edit(item: InboxItem, button: HTMLButtonElement): Promise<void> {
    trigger = document.activeElement?.hasAttribute("data-queue-row") ? document.activeElement as HTMLButtonElement : button;
    editing = { id: item.id, revision: revision(item), text: item.text };
    await tick();
    editor?.focus();
  }

  function closeEditor(): void {
    editing = undefined;
    if (trigger?.isConnected && !trigger.disabled) trigger.focus();
    else header?.focus();
  }

  function save(page: InboxPage, item: InboxItem): void {
    if (!editing || !current(item) || !view.writable || editing.text === item.text || encoder.encode(editing.text).length > 65536) return;
    act(page, item, { action: "edit_text", text: editing.text });
  }
</script>

<section class="queue" aria-label="Input queue">
  <header>
    <button type="button" class="queue-heading" bind:this={header} aria-expanded={expanded}
      aria-label="Queue entries" onclick={() => { if (expanded) editing = undefined; expanded = !expanded; }}>
      <span aria-hidden="true">≡</span> Queue <span class="count">{view.page?.total ?? ""}</span>
    </button>
    {#if view.page && view.page.total > 16}
      {@const page = view.page}
      <nav aria-label="Queue pages">
        <button type="button" title="Previous queue page" aria-label="Previous queue page" disabled={page.offset === 0}
          onclick={() => dispatch({ kind: "page", offset: page.offset - 16 })}>‹</button>
        <span>{page.offset + 1}–{page.offset + page.items.length}</span>
        <button type="button" title="Next queue page" aria-label="Next queue page" disabled={page.offset + 16 >= page.total}
          onclick={() => dispatch({ kind: "page", offset: page.offset + 16 })}>›</button>
      </nav>
    {/if}
  </header>
  {#if expanded && view.page?.total}
    {@const page = view.page}
    <ul bind:this={list}>
      {#each page.items as item, position (item.id)}
        {@const lane = inboxLane(page, item)}
        {@const index = lane.indexOf(item.id)}
        {@const inserted = item.delivery !== "next_turn"}
        {@const kind = item.held ? "Held for another branch" : item.delivery === "course_correct" ? "Course correction" : inserted ? "Inserted into the current turn" : "Queued for the next turn"}
        {@const move = view.writable && !item.held && !inserted && index >= 0}
        <li>
          <div class="queue-row" class:inserted>
            <span class="kind" title={kind} aria-label={kind} role="img">{item.held ? "‖" : inserted ? "↳" : "≡"}</span>
            <button type="button" class="preview" data-queue-row={item.id} title={item.text}
              onfocus={() => selected = item.id} onkeydown={event => rowKey(event, position)}
              onclick={event => {
                event.currentTarget.focus();
                if (view.writable && !item.held && !item.text_truncated) void edit(item, event.currentTarget);
              }}>{item.text || "Attachment"}{item.text_truncated ? "…" : ""}</button>
            {#if item.has_quote}<span class="meta" title="Includes a quote">❞</span>{/if}
            {#if item.image_count}<span class="meta" title="Attached images">▧{item.image_count}</span>{/if}
            {#if view.editable}
              <div class="queue-actions" role="group" aria-label="Queued input actions">
                {#if !item.held}
                  <button type="button" data-queue-action="edit" title="Edit text" aria-label="Edit queued text" disabled={!view.writable || item.text_truncated}
                    onclick={(event) => void edit(item, event.currentTarget)}>✎</button>
                  {#if view.insertion && (inserted || !item.separate_turn)}
                    <button type="button" data-queue-action="insert" title={inserted ? "Undo insert" : "Insert into the current turn"}
                      aria-label={inserted ? "Undo insert" : "Insert into the current turn"}
                      disabled={!view.writable || (!inserted && !page.insertion_available)}
                      onclick={() => act(page, item, { action: "set_delivery", delivery: inserted ? "next_turn" : "at_boundary" })}>{inserted ? "↶" : "↳"}</button>
                  {/if}
                  {#if !inserted}
                    <button type="button" data-queue-action="earlier" title="Move earlier" aria-label="Move earlier" disabled={!move || index === 0}
                      onclick={() => act(page, item, { action: "move", direction: "earlier", expected_order: lane })}>↑</button>
                    <button type="button" data-queue-action="later" title="Move later" aria-label="Move later" disabled={!move || index >= lane.length - 1}
                      onclick={() => act(page, item, { action: "move", direction: "later", expected_order: lane })}>↓</button>
                  {/if}
                {/if}
                <button type="button" data-queue-action="cancel" title="Cancel queued input" aria-label="Cancel queued input" disabled={!view.writable}
                  onclick={() => act(page, item, { action: "cancel" })}>×</button>
              </div>
            {/if}
          </div>
          {#if editing && current(item)}
            <form class="queue-editor" onsubmit={(event) => { event.preventDefault(); save(page, item); }}>
              <textarea rows="2" aria-label="Edit queued input" bind:this={editor} bind:value={editing.text}
                readonly={view.busy || view.retry} onkeydown={(event) => {
                  if (event.isComposing || event.keyCode === 229) return;
                  if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); closeEditor(); }
                  else if (!event.altKey && !event.metaKey && !event.shiftKey &&
                      (event.key === "Enter" || (event.ctrlKey && event.key.toLowerCase() === "s"))) {
                    event.preventDefault();
                    if (!event.repeat) event.currentTarget.form?.requestSubmit();
                  }
                }}></textarea>
              <div>
                <button type="button" onclick={closeEditor}>Close</button>
                <button type="submit" disabled={!view.writable || editing.text === item.text || encoder.encode(editing.text).length > 65536}>Save</button>
              </div>
            </form>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if view.feedback || view.busy}
    <div class="feedback"><span role="status">{view.busy ? "Saving queue change…" : view.feedback}</span>
      {#if view.retry}<button type="button" onclick={() => dispatch({ kind: "retry" })}>Retry original change</button>
      {:else if !view.page && !view.busy}<button type="button" onclick={() => dispatch({ kind: "page", offset: 0 })}>Refresh queue</button>{/if}
    </div>
  {/if}
</section>

<style>
  /* The composer is 96ch of 13px text; this panel is set in 12px, so its ch is smaller: scale it to the same width. */
  .queue { max-inline-size: calc(var(--read-width) * 13 / 12); margin: 0 auto .45rem; font: var(--fs-xs)/1.4 var(--atman-mono); color: var(--muted); }
  header, nav, .queue-row, .queue-actions, .feedback { display: flex; align-items: center; }
  header { justify-content: space-between; border-bottom: 1px solid var(--line); }
  nav { gap: .3rem; }
  ul { max-block-size: min(10rem, 25dvh); overflow: auto; padding: 0; margin: 0; list-style: none; }
  .queue-row { gap: .35rem; min-block-size: 1.65rem; padding-inline-start: .42rem; }
  .kind { flex: 0 0 1ch; color: var(--muted); }
  .inserted .kind, .inserted .preview { color: var(--accent); }
  .queue-row:has(.preview:focus-visible) { background: var(--hover); color: var(--fg); }
  .preview { padding-inline: .3rem; text-align: start; flex: 1; min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .meta, .count { color: var(--muted); }
  .queue-actions { flex: none; }
  /* Each control is a 24px square at least, so the glyphs can be hit; the label is its title. */
  /* At least 27px square in any root size (a rem here gave 22px at the 13px root). */
  .queue-actions button { min-inline-size: 28px; min-block-size: 28px; font-size: var(--fs); }
  button { border: 0; border-radius: 0; background: transparent; color: inherit; font: inherit; padding: .23rem .45rem; }
  button:disabled { opacity: .55; }
  button:not(:disabled):hover, button:focus-visible { background: var(--hover); color: var(--fg); }
  .queue-heading { color: var(--fg); }
  .queue-editor { padding: .25rem .45rem .4rem; }
  .queue-editor textarea { display: block; width: 100%; border: 1px solid var(--line); padding: .35rem .45rem; resize: vertical;
    color: var(--fg); background: var(--bg); font: inherit; }
  .queue-editor div { display: flex; justify-content: end; }
  .feedback { gap: .5rem; padding-inline: .45rem; flex-wrap: wrap; overflow-wrap: anywhere; }
</style>

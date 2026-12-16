<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import type { ApprovalAction, ApprovalSelection } from "../src/approvals.ts";
  import type { ApprovalView } from "./approval-activity.ts";
  import { allowLabel, auditRows, escapeAction, escapeLabel, escapeTitle, fieldOwnsEscape, nextSelection, queueItems, queuePosition, reviewKey, textFields, scopedEscapeLabel, scopedEscapeTitle, scopeTabs, tabText, type ReviewKey } from "./approval-review.ts";
  import { quiet, reviewTrigger } from "./approval-focus.ts";

  /** The approval review at reading width: the whole request, scope as text tabs, direct keys for the decision. */
  let { view, review, dismiss, issue, escape }: {
    view: ApprovalView;
    review: (view: ApprovalView, selection: ApprovalSelection) => boolean;
    dismiss: (view: ApprovalView) => void;
    issue: (view: ApprovalView, action: ApprovalAction) => void;
    /** Deny every pending request, then stop the turn. */
    escape: (view: ApprovalView) => void;
  } = $props();

  const risks: Readonly<Record<string, string>> = {
    workspace_external: "Outside workspace", network: "Network", irreversible: "Irreversible",
    filesystem_write: "File write", process_spawn: "Process", repository_mutation: "Repository change",
    cross_session: "Cross-session access", cross_project: "Cross-project access",
  };
  let selected = $derived(view.review);
  let single = $derived(selected?.selection.kind === "requests" ? selected.requests[0] : undefined);
  let scope = $state<{ key: string; action: "allow_tool" | "allow_path" | "allow_session" }>();
  let incomplete = $derived(selected?.requests.some(({ review }) => review.incomplete) === true);
  let tabs = $derived(scopeTabs(single, !view.currentCallOnly && !incomplete && view.writable));
  let allowAction: ApprovalAction = $derived(scope && selected && scope.key === `${view.key}/${selected.revisionKey}` &&
    tabs.some(tab => tab.action === scope?.action) ? scope.action : "allow_once");
  let items = $derived(queueItems(view.snapshot));
  let position = $derived(queuePosition(items, selected?.selection));
  let following = $derived(nextSelection(items, selected?.selection));
  let canAllow = $derived(view.canDecide && !incomplete);
  let busy = $derived(view.sending || view.checking);
  let root = $state<HTMLElement>();
  let heading = $state<HTMLElement>();

  function allow() { if (canAllow) issue(view, allowAction); }
  function decide(action: "deny" | typeof escapeAction) { if (view.canDecide) issue(view, action); }
  // A paired device sends a scoped `cancel_request`; an operator token denies the whole queue and stops the turn.
  const scoped = $derived(view.currentCallOnly);
  function esc() { if (!view.canDecide) return; if (scoped) issue(view, escapeAction); else escape(view); }
  function next() { if (following) { scope = undefined; review(view, following); } }
  function run(key: ReviewKey) {
    if (key === "allow") allow(); else if (key === "deny") decide("deny"); else if (key === "cancel") esc(); else next();
  }
  function keys(event: KeyboardEvent) {
    if (!selected || event.defaultPrevented || document.querySelector("dialog:modal")) return;
    const target = event.target instanceof Element ? event.target : null;
    // Keys inside a panel window or other dialog belong to that panel.
    if (target?.closest("dialog")) return;
    const key = reviewKey(event, {
      inside: !!target && !!root?.contains(target),
      editable: !!target?.closest(textFields),
      ownField: fieldOwnsEscape(target),
    });
    if (!key) return;
    // A letter that lands right after the review opened was most likely typed for the message box. Esc is never text.
    if (key !== "cancel" && !opening.keyReady()) return;
    event.preventDefault();
    run(key);
  }
  function hide() { scope = undefined; dismiss(view); }
  // The review opens by itself, so it must not take the keys of someone who is typing: a letter there would be a decision.
  // It also stays out of the way for 2 s after the message box was edited, and ignores a decision key for 700 ms (approval-focus.ts).
  const opening = quiet.opened();
  onMount(() => {
    const active = document.activeElement;
    const typing = active instanceof HTMLTextAreaElement || active instanceof HTMLInputElement ? active.value !== "" : false;
    if (!typing && quiet.mayFocus()) heading?.focus({ preventScroll: true });
  });
  // After the decision focus goes back to where the person works: the row that opened the review, else the message box
  // (the terminal keeps editing focus in the composer). Focus that was already elsewhere stays there.
  onDestroy(() => {
    const active = document.activeElement;
    if (active && active !== document.body && !root?.contains(active)) return;
    const button = reviewTrigger.element;
    const target = button?.isConnected && !button.closest("[hidden], [inert]") ? button
      : document.querySelector<HTMLTextAreaElement>(".composer-slot textarea:not(:disabled)");
    target?.focus({ preventScroll: true });
  });
</script>

<svelte:window onkeydown={keys} />

{#if selected}
  <section class="approval-wide" bind:this={root} aria-label="Approval review" data-approval-review>
    <header>
      <h3 tabindex="-1" bind:this={heading}><span aria-hidden="true">⚑</span> Approval</h3>
      <span class="title" title={selected.label}>{selected.label}</span>
      <button type="button" class="hide" aria-label="Hide approval review" title="Hide review" onclick={hide}>× Hide</button>
    </header>
    {#if items.length > 1}
      <p class="queue"><span>{position.index} of {position.total} queued</span>
        <button type="button" disabled={!following} aria-keyshortcuts="n" onclick={next}>[n] next</button></p>
    {/if}
    {#if selected.selection.kind === "group"}
      <div class="members">
        <p class="muted">Members · {selected.requests.length}</p>
        <ol>{#each selected.requests as member (member.id)}<li title={member.toolUseId ?? member.id}><span class="tool">{member.tool || "Tool call"}</span> {member.review.intent || ""}</li>{/each}</ol>
      </div>
    {/if}
    {#each selected.requests as request (request.id)}
      {@const detail = request.review}
      {@const audit = auditRows(request.audit)}
      <div class="request">
        <dl>
          <dt>tool</dt><dd title={request.toolUseId ?? request.id}>{request.tool || "Tool call"}</dd>
          {#if detail.flow_access}
            {@const fa = detail.flow_access}
            <dt>boundary</dt>
            <dd class="flow-boundary">
              <span class={fa.cross_project ? "state-warn" : "flow-same"}>{fa.cross_project ? "[Cross Project]" : "[Same Project]"}</span>
              <span>{fa.target_session_title || (fa.target_kind === "all_sessions" ? "All sessions on host" : fa.target_session_id ?? "Target session")}</span>
            </dd>
            {#if fa.target_project}
              <dt>project</dt>
              <dd>
                {#if fa.cross_project && fa.source_project}
                  <code>{fa.source_project}</code> → <code>{fa.target_project}</code>
                {:else}
                  <code>{fa.target_project}</code>
                {/if}
              </dd>
            {/if}
            {#if fa.actions.length}
              <dt>actions</dt>
              <dd class="flow-actions">{#each fa.actions as action}<code>{action}</code>{/each}</dd>
            {/if}
            {#if allowAction === "allow_session" && fa.remembered_actions.length}
              <dt>remembered</dt>
              <dd class="flow-actions">{#each fa.remembered_actions as action}<code>{action}</code>{/each}</dd>
            {/if}
          {/if}
          {#if detail.execution_boundary === "direct"}<dt>boundary</dt><dd class="state-bad">runs directly on the host</dd>
          {:else if detail.execution_boundary === "sandboxed"}<dt>boundary</dt><dd>runs in the sandbox</dd>{/if}
          {#if detail.risks.length || detail.network}
            <dt>risks</dt>
            <dd class="risks">{#each detail.risks as risk}<span class="state-warn">[!] {risks[risk] ?? risk}</span>{/each}{#if detail.network && !detail.risks.includes("network")}<span class="state-warn">[!] Network</span>{/if}</dd>
          {/if}
          {#if detail.cwd}<dt>directory</dt><dd><code>{detail.cwd}</code></dd>{/if}
          {#each detail.targets.filter(target => target !== detail.cwd) as target}<dt>target</dt><dd><code>{target}</code></dd>{/each}
        </dl>
        {#if detail.preview}<pre>{detail.preview}</pre>{/if}
        {#if audit.length}
          <details class="audit">
            <summary>Audit</summary>
            <dl>{#each audit as [label, value]}<dt>{label}</dt><dd>{value}</dd>{/each}</dl>
          </details>
        {/if}
      </div>
    {/each}
    {#if incomplete}<p class="note">Review the complete request in the terminal before allowing it.</p>{/if}
    {#if !view.writable}<p class="note">This owner provides read-only review.</p>{/if}
    {#if busy}<p class="note" role="status">{view.sending ? "Sending decision…" : "Checking decision…"}</p>{/if}
    <div class="scope" role="group" aria-label="Approval scope">
      {#each tabs as tab (tab.action)}
        <button type="button" class="tab" title={tab.title} aria-pressed={allowAction === tab.action}
          onclick={() => scope = tab.action === "allow_once" || !selected ? undefined : { key: `${view.key}/${selected.revisionKey}`, action: tab.action }}>{tabText(tab.label, allowAction === tab.action)}</button>
      {/each}
    </div>
    <div class="decide" role="group" aria-label="Decide approval">
      <button type="button" class="primary" aria-keyshortcuts="a" aria-disabled={!canAllow} onclick={allow}>[a] {allowLabel(selected, allowAction)}</button>
      <button type="button" class="danger" aria-keyshortcuts="d" aria-disabled={!view.canDecide} onclick={() => decide("deny")}>[d] Deny</button>
      <button type="button" aria-keyshortcuts="Escape" aria-disabled={!view.canDecide} title={scoped ? scopedEscapeTitle : escapeTitle}
        onclick={esc}>[Esc] {scoped ? scopedEscapeLabel : escapeLabel}</button>
    </div>
  </section>
{/if}

<style>
  .approval-wide { inline-size: min(100%, var(--read-width)); max-block-size: 100%; overflow: auto; pointer-events: auto; display: grid; gap: 12px; align-content: start;
    padding: 12px; background: var(--panel); border-inline-start: 3px solid var(--warn); font-size: var(--fs); }
  header { display: flex; align-items: center; gap: 2ch; min-block-size: var(--row-h); background: var(--band); margin: -12px -12px 0; padding-inline: 12px 0; }
  /* The heading takes the focus when the review opens; its ring gets 1ch of room so it does not touch the ⚑ glyph or the word. */
  h3 { margin: 0 0 0 -1ch; padding-inline: 1ch; font-size: var(--fs); }
  h3:focus-visible { outline-offset: 0; }
  h3 span { color: var(--warn); margin-inline-end: 1ch; }
  .title { flex: 1; min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); }
  .hide { min-block-size: var(--row-h); background: transparent; color: var(--muted); }
  p { margin: 0; }
  .queue { display: flex; align-items: center; justify-content: space-between; gap: 2ch; color: var(--muted); }
  .queue button { background: transparent; color: var(--accent); min-block-size: var(--row-h); }
  .request { display: grid; gap: 12px; min-inline-size: 0; }
  .request + .request { border-block-start: 1px dashed var(--line); padding-block-start: 12px; }
  dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 4px 3ch; margin: 0; }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .risks { display: flex; flex-wrap: wrap; gap: 0 2ch; }
  .flow-boundary, .flow-actions { display: flex; flex-wrap: wrap; gap: 0 1ch; align-items: baseline; }
  .flow-same { color: var(--accent); font-weight: 600; }
  .flow-actions code { padding-inline: 1ch; background: var(--code-bg); }
  code, pre { font-family: var(--atman-mono); overflow-wrap: anywhere; }
  pre { margin: 0; padding: 10px 2ch; background: var(--code-bg); white-space: pre-wrap; font-size: var(--fs); max-block-size: 40dvh; overflow: auto; }
  .note { color: var(--warn); }
  .muted { color: var(--muted); }
  .members { display: grid; gap: 4px; }
  .members ol { margin: 0; padding-inline-start: 3ch; }
  .members .tool { color: var(--muted); }
  .audit summary { cursor: pointer; color: var(--muted); }
  .audit dl { margin-block-start: 4px; }
  .scope, .decide { display: flex; flex-wrap: wrap; gap: 12px; }
  .scope .tab { padding-inline: 2ch; }
  button[aria-disabled="true"] { opacity: 0.4; cursor: default; }
</style>

<script module lang="ts">
  import type { Dtos } from "../src/index.ts";

  import type { OverviewView } from "./flow-overview.ts";
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { safeText } from "./tool-safe.ts";
  import { contextRows } from "./context-rows.ts";

  let { view, refresh, flows }: {
    view: OverviewView | undefined;
    refresh: () => void;
    flows?: Snippet;
  } = $props();

  const todoMark = {
    pending: "○", in_progress: "⚡", done: "✓", cancelled: "✗",
  } satisfies Record<Dtos["OverviewTodoStatus"], string>;
  const todoState = {
    pending: "Pending", in_progress: "In progress", done: "Done", cancelled: "Cancelled",
  } satisfies Record<Dtos["OverviewTodoStatus"], string>;
  const pauseReason = {
    user_requested: "Paused by user", parent_requested: "Paused by parent", completed: "Completed",
    needs_input: "Needs input", blocked: "Blocked", cancelled: "Cancelled", run_failed: "Run failed",
    interrupted: "Interrupted",
  } satisfies Record<Dtos["OverviewGoalPauseReason"], string>;
  const mcpState = {
    disabled: "Disabled", pending: "Pending", connecting: "Connecting", connected: "Connected",
    error: "Error", disconnected: "Disconnected", timeout: "Timed out",
  } satisfies Record<Dtos["OverviewMcpState"], string>;
  // The MCP row glyphs and colours of the terminal sidebar (sidebar.rs, MCP section).
  const mcpGlyph = {
    disabled: "◌", pending: "○", connecting: "◐", connected: "●", error: "✗", disconnected: "⏏", timeout: "⏱",
  } satisfies Record<Dtos["OverviewMcpState"], string>;
  let snapshot = $derived(view?.snapshot);
  let context = $derived(view?.resources?.context);
  let rows = $derived(context ? contextRows(context) : []);
  let mcp = $derived(view?.resources?.mcp);
  let plan = $derived(snapshot?.planning.plan);
  let count = $derived(snapshot?.planning.todo_counts);
  let total = $derived(count ? count.pending + count.in_progress + count.done + count.cancelled : 0);
</script>

{#snippet text(value: Dtos["OverviewText"])}
  {value.text}{#if value.truncated}<span class="muted" title="Truncated by the host"><span aria-hidden="true">…</span><span class="sr-only"> (truncated)</span></span>{/if}
{/snippet}

{#if view}
  {#key view.key}
    {#if snapshot?.goal || plan || total > 0 || (snapshot && view?.manageGoal)}
      <div class="overview-planning">
        {#if snapshot?.goal}
          {@const goal = snapshot.goal}
          <details class="overview-section" open>
            <summary><span>Goal</span><span class="meter" class:active={goal.status === "active"}>
              {goal.status === "active" ? "Active" : goal.pause_reason ? pauseReason[goal.pause_reason] : "Paused"}
            </span></summary>
            {#if view?.manageGoal}<button class="goal-edit" onclick={view.manageGoal}>Manage goal</button>{/if}
            <p class="goal-text" title={goal.objective.text}>{@render text(goal.objective)}</p>
          </details>
        {/if}
        {#if !snapshot?.goal && view?.manageGoal}<button class="goal-edit" onclick={view.manageGoal}>Set goal</button>{/if}
        {#if plan}
          <details class="overview-section" open>
            <summary><span>Plan</span><span class="meter" aria-label={plan.done + " of " + plan.total + " steps done"}>{plan.done}/{plan.total}</span></summary>
            <p class="plan-title">{@render text(plan.title)}</p>
            <ol class="steps">
              {#each plan.steps as step (step.index)}
                <li class:done={step.done}>
                  <span aria-hidden="true" class="mark">{step.done ? "✓" : "○"}</span>
                  <span class="sr-only">{step.done ? "Done: " : "Pending: "}</span>
                  <span class="step-index" aria-hidden="true">{step.index + 1}.</span>
                  <span>{@render text(step.text)}</span>
                </li>
              {/each}
            </ol>
            {#if plan.steps_truncated}<p class="muted limit">Showing {plan.steps.length} of {plan.total} steps</p>{/if}
          </details>
        {/if}
        {#if total > 0}
          <details class="overview-section" open>
            <summary><span>Todos</span><span class="meter" aria-label={(count?.done ?? 0) + " of " + total + " tasks done"}>{count?.done ?? 0}/{total}</span></summary>
            <ul class="todos">
              {#each snapshot?.planning.todos ?? [] as todo (todo.id)}
                <li>
                  <details class="todo">
                    <summary>
                      <span class="todo-label">
                        <span class="mark" data-status={todo.status} aria-hidden="true">{todoMark[todo.status]}</span>
                        <span class="sr-only">{todoState[todo.status]}: </span>
                        <span>{#if todo.why.text}{@render text(todo.why)}{:else}{@render text(todo.where)}{/if}</span>
                      </span>
                    </summary>
                    <dl>
                      {#if todo.where.text}<dt>Where</dt><dd>{@render text(todo.where)}</dd>{/if}
                      {#if todo.how.text}<dt>How</dt><dd>{@render text(todo.how)}</dd>{/if}
                      {#if todo.expected_result.text}<dt>Expected</dt><dd>{@render text(todo.expected_result)}</dd>{/if}
                    </dl>
                  </details>
                </li>
              {/each}
            </ul>
            {#if snapshot?.planning.todos_truncated}<p class="muted limit">Showing {snapshot.planning.todos.length} of {total} tasks</p>{/if}
          </details>
        {/if}
      </div>
    {/if}
    {#if view.failed}
      <div class="overview-feedback">
        <span role="status">{snapshot || view.resources ? "Overview could not refresh" : "Overview unavailable"}</span>
        <button type="button" onclick={refresh}>Retry</button>
      </div>
    {:else if view.reading && !snapshot}
      <p class="overview-feedback" role="status"><span class="loading-mark" aria-hidden="true"></span><span class="sr-only">Loading overview</span></p>
    {/if}
  {/key}
{/if}

{@render flows?.()}

{#key view?.key}
  {#if context}
    <details class="overview-section overview-resource" open>
      <summary><span>Context</span></summary>
      <dl class="context-metrics">
        {#each rows as row (row.key)}
          <dt>{row.key}</dt>
          <dd title={row.parts.map(part => part.text).join("")}>{#each row.parts as part}<span data-tone={part.tone} class:bar={part.bar}>{part.text}</span>{/each}</dd>
        {/each}
      </dl>
    </details>
  {:else if view?.resourcesOnly && view.resources}
    <section class="workspace-summary" aria-label="Context">
      <h3>Context</h3>
      <p class="muted">This Flow has no model or context usage to show yet.</p>
    </section>
  {/if}
  {#if mcp}
    <details class="overview-section overview-resource" open>
      <summary><span>MCP</span><span class="meter" aria-label={mcp.connected + " of " + mcp.total + " connected"}>{mcp.connected}/{mcp.total}</span></summary>
      <ul class="mcp-servers">
        {#each mcp.servers as server}
          {@const detailText = `${server.transport}${server.tool_count != null && server.state === "connected" ? ` · ${server.tool_count} tools` : ` · ${mcpState[server.state]}`}`}
          <li data-state={server.state}>
            <span class="mcp-glyph" aria-hidden="true">{mcpGlyph[server.state]}</span>
            <span class="mcp-name" title={server.name.text}>{@render text(server.name)}</span>
            <span class="mcp-detail" title={`${server.name.text} · ${detailText} · ${mcpState[server.state]}`}>{server.transport}{#if server.tool_count != null && server.state === "connected"}{" · "}{server.tool_count} tools{:else}{" · "}{mcpState[server.state]}{/if}<span class="sr-only"> · {mcpState[server.state]}</span></span>
            {#if server.message}<span class="reason" title={safeText(server.message.text)}>{safeText(server.message.text)}{#if server.message.truncated}…{/if}</span>{/if}
          </li>
        {/each}
      </ul>
      {#if mcp.servers.length < mcp.total}<p class="muted limit">Showing {mcp.servers.length} of {mcp.total} servers</p>{/if}
    </details>
  {:else if view?.resourcesOnly && view.resources}
    <section class="workspace-summary" aria-label="MCP">
      <h3>MCP</h3>
      <p class="muted">No MCP status reported.</p>
    </section>
  {/if}
{/key}

{#if snapshot?.workspace || snapshot?.project_root}
  <section class="workspace-summary" aria-label="Workspace">
    <h3>Workspace</h3>
    {#if snapshot.workspace}
      <p class="workspace-path" title={snapshot.workspace.path.text}>{@render text(snapshot.workspace.path)}</p>
      <p class="muted">{snapshot.workspace.kind === "allocate" ? "Recorded · allocation" : "Recorded · shared"}</p>
    {/if}
    {#if snapshot.project_root}
      <p class="workspace-path" title={snapshot.project_root.text}>{@render text(snapshot.project_root)}</p>
      <p class="muted">Project root</p>
    {/if}
  </section>
{/if}

<style>
  /*
   * The right panel as the terminal sidebar draws it (sidebar.rs): a section is its header (› closed, ⌄ open, in the
   * accent colour, a count on the right) over rows indented two columns. Text is --fg, labels and counts --muted,
   * glyphs and units --faint. Context is a key column and a value column that never wraps.
   */
  .goal-edit { color: var(--accent); margin-inline: 4ch 2ch; padding: 0 1ch; min-block-size: var(--row-h); }
  .overview-planning { display: grid; min-inline-size: 0; }
  .overview-section, .workspace-summary { min-inline-size: 0; font: var(--fs-xs)/1.6 var(--atman-mono); }
  summary { list-style: none; cursor: pointer; }
  summary::-webkit-details-marker { display: none; }
  summary:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  summary:hover { background: var(--hover); }
  .overview-section > summary {
    display: grid;
    grid-template-columns: 2ch minmax(0, 1fr) auto;
    align-items: baseline;
    padding: .5lh 2ch;
    color: var(--accent);
    font-weight: 700;
  }
  .overview-section > summary::before { content: "›"; }
  .overview-section[open] > summary::before { content: "⌄"; }
  .meter, .muted, .step-index { color: var(--muted); }
  .meter { font-weight: 400; font-variant-numeric: tabular-nums; text-align: end; }
  .meter.active { color: var(--accent); }
  p { margin: 0; }
  .overview-resource { margin-block: 0; }

  /* Context: "key:" column as wide as the longest key, then the value; nothing wraps. */
  .context-metrics, .mcp-servers { margin: 0; padding: 0 2ch .5lh 4ch; font-size: var(--fs-xs); }
  .context-metrics { display: grid; grid-template-columns: 8ch minmax(0, 1fr); container-type: inline-size; }
  .context-metrics dt { color: var(--faint); white-space: nowrap; }
  .context-metrics dt::after { content: ":"; }
  .context-metrics dd { margin: 0; min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-variant-numeric: tabular-nums; }
  .context-metrics [data-tone="dim"] { color: var(--faint); }
  .context-metrics [data-tone="ok"] { color: var(--success); }
  .context-metrics [data-tone="warn"] { color: var(--warn); }
  .context-metrics [data-tone="bad"] { color: var(--danger); }
  /* The bar is the first thing to go in a narrow panel, then the budget (window_parts). */
  @container (max-width: 22ch) { .context-metrics .bar { display: none; } }

  /* MCP: glyph, name, transport and tool count, one row each. */
  .mcp-servers { list-style: none; min-inline-size: 0; }
  .mcp-servers li { display: grid; grid-template-columns: 2ch minmax(0, 1fr) auto; column-gap: 1ch; align-items: baseline; }
  .mcp-name { min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--fg); }
  .mcp-detail { flex: none; color: var(--faint); white-space: nowrap; }
  .mcp-servers [data-state="connected"] .mcp-glyph { color: var(--success); }
  .mcp-servers :is([data-state="connecting"], [data-state="timeout"]) .mcp-glyph { color: var(--warn); }
  .mcp-servers :is([data-state="error"], [data-state="disconnected"]) .mcp-glyph { color: var(--danger); }
  .mcp-servers :is([data-state="disabled"], [data-state="pending"]) .mcp-glyph { color: var(--faint); }
  .mcp-servers .reason { grid-column: 2 / -1; color: var(--danger); overflow-wrap: anywhere; }

  .goal-text, .plan-title, .limit { padding: 0 2ch .5lh 4ch; }
  .goal-text, .plan-title, li, .workspace-summary, .overview-feedback, .limit { overflow-wrap: anywhere; }
  .goal-text, li, dd { white-space: pre-wrap; }
  .plan-title { font-weight: 700; }
  .steps, .todos { list-style: none; padding: 0 2ch .5lh 4ch; margin: 0; }
  .steps li { display: grid; grid-template-columns: 2ch 2ch 3ch minmax(0, 1fr); column-gap: 1ch; align-items: baseline; padding: 0; }
  .steps li::before { content: "│"; color: var(--faint); }
  .steps li:only-child::before { content: " "; }
  .steps li.done { color: var(--muted); }
  .mark { text-align: center; color: var(--faint); }
  .done .mark, .mark[data-status="done"] { color: var(--success); }
  .mark[data-status="in_progress"] { color: var(--warn); font-weight: 700; }
  .mark[data-status="cancelled"] { color: var(--faint); }
  .step-index { text-align: end; }
  .todo-label { display: grid; grid-template-columns: 2ch minmax(0, 1fr); column-gap: 1ch; align-items: baseline; }
  .todos summary { display: grid; grid-template-columns: minmax(0, 1fr) 2ch; align-items: baseline; padding: 0; }
  .todos summary::after { content: "+"; color: var(--faint); text-align: center; }
  .todos details[open] > summary::after { content: "−"; }
  .todos [data-status="cancelled"] ~ span { text-decoration: line-through; color: var(--faint); }
  .todos dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 0 2ch; margin: 0 0 .5lh 3ch; }
  .todos dt { color: var(--faint); }
  .todos dd { margin: 0; }
  .workspace-summary { display: grid; gap: 0; padding: .5lh 2ch; margin-block: 0; }
  .workspace-summary h3 { margin: 0; font-size: var(--fs-xs); font-weight: 700; color: var(--accent); }
  .workspace-path { font-family: var(--atman-mono, monospace); }
  .overview-feedback { display: flex; align-items: center; gap: 1ch; padding: .5lh 2ch; color: var(--muted); font-size: var(--fs-xs); }
  .overview-feedback button { padding: 0 1ch; }
  .sr-only { position: absolute; inline-size: 1px; block-size: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
</style>

<script module lang="ts">
  import type { Dtos } from "../src/index.ts";

  import type { OverviewView } from "./flow-overview.ts";
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { safeText } from "./tool-safe.ts";

  let { view, refresh, flows }: {
    view: OverviewView | undefined;
    refresh: () => void;
    flows?: Snippet;
  } = $props();

  const todoMark = {
    pending: "○", in_progress: "◐", done: "✓", cancelled: "×",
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
  const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
  let snapshot = $derived(view?.snapshot);
  let context = $derived(view?.resources?.context);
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
            <p class="goal-text">{@render text(goal.objective)}</p>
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
        {#if context.model}<dt>Model</dt><dd>{@render text(context.model)}</dd>{/if}
        {#if context.window_tokens != null}
          <dt>Window</dt>
          <dd>{number.format(context.window_tokens)}{#if context.window_budget != null} / {number.format(context.window_budget)}{/if} tokens</dd>
        {/if}
        {#if context.tokens_in || context.tokens_out}
          <dt>Input / output</dt><dd>{number.format(context.tokens_in)} / {number.format(context.tokens_out)} tokens</dd>
        {/if}
        {#if context.cache_read || context.cache_write}
          <dt>Cache read / write</dt><dd>{number.format(context.cache_read)} / {number.format(context.cache_write)} tokens</dd>
        {/if}
        {#if context.last_ttft_ms != null}<dt>First token</dt><dd>{number.format(context.last_ttft_ms)} ms</dd>{/if}
        {#if context.last_tokens_per_sec != null}<dt>Rate</dt><dd>{number.format(context.last_tokens_per_sec)} tokens/s</dd>{/if}
        {#if context.memory_recent_count}<dt>Recent memory</dt><dd>{number.format(context.memory_recent_count)}</dd>{/if}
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
          <li><span>{@render text(server.name)}</span><span class="muted">{server.transport} · {mcpState[server.state]}{#if server.tool_count != null} · {server.tool_count} tools{/if}</span>
            {#if server.message}<span class="reason" title="Why this server is not connected">{safeText(server.message.text)}{#if server.message.truncated}…{/if}</span>{/if}</li>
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
      <p class="workspace-path">{@render text(snapshot.workspace.path)}</p>
      <p class="muted">{snapshot.workspace.kind === "allocate" ? "Recorded · allocation" : "Recorded · shared"}</p>
    {/if}
    {#if snapshot.project_root}
      <p class="workspace-path">{@render text(snapshot.project_root)}</p>
      <p class="muted">Project root</p>
    {/if}
  </section>
{/if}

<style>
  .goal-edit { color: var(--accent); padding: .15lh 1ch; }
  .overview-planning { display: grid; }
  .overview-section, .workspace-summary { min-inline-size: 0; }
  summary { list-style: none; cursor: pointer; }
  summary::-webkit-details-marker { display: none; }
  summary:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  summary:hover { background: var(--hover); }
  .overview-section > summary {
    display: grid;
    grid-template-columns: .65rem minmax(0, 1fr) auto;
    align-items: center;
    gap: .35rem;
    padding: .65rem .65rem .4rem;
    color: var(--accent);
    font-size: var(--fs-xs);
    font-weight: 600;
  }
  .overview-section > summary::before { content: "+"; text-align: center; }
  .overview-section[open] > summary::before { content: "−"; }
  .meter, .muted, .step-index, dt { color: var(--muted); }
  .meter { font-weight: 400; font-variant-numeric: tabular-nums; text-align: end; }
  .meter.active { color: var(--accent); }
  p { margin: 0; }
  .overview-resource { margin-block: .3rem; }
  .context-metrics, .mcp-servers { margin: 0; padding: .15rem .65rem .5rem 1.65rem; font-size: var(--fs-xs); }
  .context-metrics { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: .2rem .6rem; }
  .context-metrics dd { margin: 0; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
  .mcp-servers { list-style: none; }
  .mcp-servers li { display: grid; gap: .15rem; padding-block: .16rem; }
  .mcp-servers .reason { color: var(--danger); }
  .goal-text, .plan-title, .limit { padding: .15rem .65rem .5rem 1.65rem; }
  .goal-text, .plan-title, li, .workspace-summary, .overview-feedback, .limit { font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .goal-text, li, dd { white-space: pre-wrap; }
  .plan-title { font-weight: 600; }
  .steps, .todos { list-style: none; padding: 0 .65rem .35rem 1.65rem; margin: 0; }
  .steps li { display: grid; grid-template-columns: .9rem max-content minmax(0, 1fr); align-items: baseline; gap: .25rem; padding: .14rem 0; }
  .steps li.done { color: var(--muted); }
  .mark { text-align: center; color: var(--muted); }
  .done .mark, .mark[data-status="done"] { color: var(--success, var(--accent)); }
  .mark[data-status="in_progress"] { color: var(--warn, var(--accent)); }
  .todo-label { display: grid; grid-template-columns: .9rem minmax(0, 1fr); gap: .35rem; align-items: baseline; }
  .todos summary { display: grid; grid-template-columns: minmax(0, 1fr) .65rem; gap: .2rem; align-items: baseline; padding: .18rem .25rem; margin-inline: -.25rem; }
  .todos summary::after { content: "+"; color: var(--muted); text-align: center; }
  .todos details[open] > summary::after { content: "−"; }
  .todos dl { display: grid; gap: .15rem; margin: .25rem 0 .45rem 1.25rem; }
  .todos dd { margin: 0 0 .14rem; }
  .workspace-summary { display: grid; gap: .32rem; padding: .7rem .65rem; margin-block: .3rem; line-height: 1.5; }
  .workspace-summary h3 { margin: 0; font-size: var(--fs-xs); font-weight: 600; color: var(--heading); }
  .workspace-path { font-family: var(--atman-mono, monospace); }
  .overview-feedback { display: flex; align-items: center; gap: .4rem; padding: .45rem .65rem; color: var(--muted); }
  .overview-feedback button { padding: .18rem .42rem; }
  .sr-only { position: absolute; inline-size: 1px; block-size: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
</style>

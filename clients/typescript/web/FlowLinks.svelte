<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  import { useNames } from "./names.ts";
  const names = useNames();

  let { flow, current, navigateTo }: {
    flow: FlowClient;
    current: () => boolean;
    navigateTo: (session: string, flow?: Dtos["FlowAddress"]) => void;
  } = $props();

  let global = $state(false);
  let focused = $state(true);
  let kind = $state<Dtos["LinkKind"] | "all">("all");
  let rows = $state.raw<readonly Dtos["FlowLink"][]>([]);
  let grants = $state.raw<readonly Dtos["SessionAccessGrantView"][]>([]);
  let grantsLoaded = $state(false);
  let revoking = $state<string>();
  let failures = $state.raw<readonly string[]>([]);
  let scanned = $state(0);
  let total = $state(0);
  let next = $state<string>();
  let problem = $state("");
  let busy = $state(false);
  let loaded = $state(false);
  let active: AbortController | undefined;

  const kinds = { created: "Created", read: "Read", watch: "Watch", interject: "Interject" } as const;
  const same = (address: Dtos["FlowAddress"]) => address.session_id === flow.address.session_id &&
    address.instance_id === flow.address.instance_id;
  const involves = (link: Dtos["FlowLink"]) => same(link.source) || link.target.kind === "all_sessions" ||
    (link.target.kind === "session" && link.target.target === flow.address.session_id) ||
    (link.target.kind === "flow" && same(link.target.target));
  const shown = $derived(rows.filter(row => (!focused || involves(row)) && (kind === "all" || row.kind === kind)));
  const short = (address: Dtos["FlowAddress"]) => names.flowLabel(address);
  const full = (address: Dtos["FlowAddress"]) => address.session_id + " / " + address.instance_id;

  async function loadGrants(signal?: AbortSignal) {
    try {
      const access = await flow.sessionAccess(signal ? { signal } : {});
      if (signal?.aborted || !current()) return;
      grants = access.grants;
      grantsLoaded = true;
    } catch (error) {
      if (signal?.aborted || !current()) return;
      // Older daemons or scoped devices may not advertise session.access.
      if (error instanceof Error && !/not found|unavailable|unsupported|method/i.test(error.message)) {
        problem ||= error.message;
      }
    }
  }

  async function revoke(grantId: string) {
    if (revoking || !current()) return;
    revoking = grantId;
    problem = "";
    try {
      await flow.revokeSessionAccess(grantId);
      if (!current()) return;
      grants = grants.filter(g => g.grant_id !== grantId);
    } catch (error) {
      if (current()) problem = error instanceof Error ? error.message : "Could not revoke access grant.";
    } finally {
      if (revoking === grantId) revoking = undefined;
    }
  }

  async function load(before?: string) {
    if (!current()) return;
    active?.abort();
    const read = active = new AbortController();
    busy = true;
    problem = "";
    try {
      if (!before) void loadGrants(read.signal);
      const result = await flow.links(global, before, { signal: read.signal });
      if (read !== active || !current()) return;
      rows = before ? [...rows, ...result.links] : result.links;
      failures = before ? [...failures, ...result.failures] : result.failures;
      scanned = (before ? scanned : 0) + result.inspected;
      total = result.total_sessions;
      next = result.next ?? undefined;
      loaded = true;
    } catch (error) {
      if (read === active && current()) problem = error instanceof Error ? error.message : "Could not read Links.";
    } finally {
      if (read === active) { active = undefined; busy = false; }
    }
  }

  function scope(value: boolean) {
    if (value === global) return;
    global = value;
    rows = []; failures = []; next = undefined; scanned = total = 0; loaded = false;
    void load();
  }

  onMount(() => {
    void load();
    return () => { active?.abort(); active = undefined; };
  });
</script>

<div class="toolbar" aria-label="Links scope">
  <button type="button" aria-pressed={!global} onclick={() => scope(false)}>This Session</button>
  <button type="button" aria-pressed={global} onclick={() => scope(true)}>All Sessions</button>
  <button type="button" aria-pressed={focused} onclick={() => focused = !focused}>Focused Flow</button>
  <select aria-label="Relationship" bind:value={kind}>
    <option value="all">All relationships</option>
    {#each Object.entries(kinds) as [value, label]}<option {value}>{label}</option>{/each}
  </select>
  <button type="button" disabled={busy} onclick={() => load()}>Refresh</button>
</div>

{#if grantsLoaded && grants.length > 0}
  <section class="grants" aria-label="Cross-session access grants">
    <p class="section-head">Access Grants ({grants.length})</p>
    <ul>
      {#each grants as grant (grant.grant_id)}
        {@const target = grant.target}
        <li class="grant-row">
          <span class={grant.cross_project ? "state-warn" : "grant-same"}>{grant.cross_project ? "[Cross Project]" : "[Same Project]"}</span>
          {#if target.kind === "flow"}
            {@const targetFlow = target.flow}
            <button type="button" title={full(targetFlow)} onclick={() => navigateTo(targetFlow.session_id, targetFlow)}>
              {grant.target_session_title || short(targetFlow)}
            </button>
          {:else if target.kind === "session"}
            {@const targetSession = target.session_id}
            <button type="button" title={targetSession} onclick={() => navigateTo(targetSession)}>
              {grant.target_session_title || names.sessionLabel(targetSession)}
            </button>
          {:else}
            <span>All sessions on host</span>
          {/if}
          <span class="grant-actions">{grant.actions.join(", ")}</span>
          {#if grant.target_project_root}<code class="grant-root">{grant.target_project_root}</code>{/if}
          <button type="button" class="danger revoke" disabled={revoking === grant.grant_id} onclick={() => revoke(grant.grant_id)}>
            {revoking === grant.grant_id ? "Revoking…" : "Revoke"}
          </button>
        </li>
      {/each}
    </ul>
  </section>
{/if}

<ul aria-label="Relationships">
  {#each shown as row}
    {@const recipient = row.target}
    <li class:inactive={!row.active}>
      <button type="button" title={full(row.source)} onclick={() => navigateTo(row.source.session_id, row.source)}>{same(row.source) ? "This Flow" : short(row.source)}</button>
      <span>{kinds[row.kind]} →</span>
      {#if recipient.kind === "flow"}
        <button type="button" title={full(recipient.target)} onclick={() => navigateTo(recipient.target.session_id, recipient.target)}>{same(recipient.target) ? "This Flow" : short(recipient.target)}</button>
      {:else if recipient.kind === "session"}
        <button type="button" title={recipient.target} onclick={() => navigateTo(recipient.target)}>{names.sessionLabel(recipient.target)}</button>
      {:else}
        <span>All Sessions</span>
      {/if}
      {#if !row.active}<span>Ended</span>{/if}
    </li>
  {/each}
</ul>

{#if loaded && !shown.length}<p>{next ? "No matching links in the Sessions inspected so far." : "No matching links."}</p>{/if}
{#if global && loaded}<p class="progress">{scanned} / {total} Sessions inspected</p>{/if}
{#if next}<button type="button" disabled={busy} onclick={() => load(next)}>Scan more Sessions</button>{/if}
{#each failures as failure}<p class="progress">{failure}</p>{/each}
{#if busy}<p role="status"><WorkMark running /> Reading Links…</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}

<style>
  .toolbar, li { display: flex; align-items: center; flex-wrap: wrap; gap: 1ch; }
  .toolbar { margin-bottom: .8lh; }
  button[aria-pressed="true"] { color: var(--accent); }
  ul { padding: 0; margin: 0; list-style: none; }
  li { padding: .4lh 0; border-block-start: 1px solid var(--line); }
  .inactive, .progress, .grant-actions, .grant-root { color: var(--muted); overflow-wrap: anywhere; }
  .grants { margin-block-end: 1lh; padding-block-end: .4lh; border-block-end: 1px dashed var(--line); }
  .section-head { margin: 0 0 .4lh; color: var(--muted); font-size: var(--fs-xs); text-transform: uppercase; letter-spacing: 0.06em; }
  .grant-same { color: var(--accent); font-weight: 600; }
  .grant-root { font-family: var(--atman-mono); font-size: var(--fs-xs); }
  .revoke { margin-inline-start: auto; }
</style>

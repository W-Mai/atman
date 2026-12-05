<script lang="ts">
  import { onMount } from "svelte";
  import type { AtmanClient, Dtos } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  import LeaveReview from "./LeaveReview.svelte";
  import SessionPick from "./SessionPick.svelte";
  import FlowPick from "./FlowPick.svelte";
  import { shortId, useNames } from "./names.ts";
  const names = useNames();
  import { changed, saveShortcut, sorted } from "./edit-guard.ts";

  let { api, focus, current, navigateTo }: {
    api: AtmanClient;
    focus: Dtos["FlowAddress"];
    current: () => boolean;
    navigateTo: (session: string, flow?: Dtos["FlowAddress"]) => void;
  } = $props();

  type Grant = Dtos["ManagementGrant"];
  type Target = Dtos["ManagementTarget"];
  type Action = Dtos["ManagementAction"];
  const permissions = {
    discover: "Discover", read_output: "Read output", read_context: "Read context", send: "Send",
    watch: "Watch", control: "Control", rename: "Rename", manage_goal: "Manage goal",
    delegate: "Delegate permissions", approve_permission: "Approve tool permissions",
  } satisfies Record<Action, string>;
  let view = $state.raw<Dtos["ManagementProfileView"]>();
  let binding = $derived(view?.profile.management);
  let mode = $state<"list" | "binding" | "grant">("list");
  let sourceId = $state("");
  let targetKind = $state<Target["kind"]>("flow");
  let targetSession = $state("");
  let targetFlow = $state("");
  let actions = $state<Action[]>([]);
  let editId = $state<string>();
  let revokeId = $state<string>();
  let replacement = $state("");
  let flows = $state.raw<readonly Dtos["FlowListEntry"][]>([]);
  let next = $state<string>();
  let busy = $state(false);
  let loadingFlows = $state(false);
  let problem = $state("");
  let notice = $state("");
  let disposed = false;
  let read: AbortController | undefined;
  let list: AbortController | undefined;
  let prepared: { key: string; request: Dtos["SelectManagementRequest"] } | undefined;
  const available = () => !disposed && current();
  let snapshot: unknown;
  let leaving = $state<() => void>();
  const fields = () => mode === "binding" ? { replacement: replacement.trim() }
    : { sourceId, targetKind, targetSession: targetSession.trim(), targetFlow: targetFlow.trim(), actions: sorted(actions) };
  /** Run `then` now, or after the user decides what to do with an unsaved grant or Session choice. */
  export function leave(then: () => void) {
    if (mode !== "list" && changed(snapshot, fields())) leaving = then; else then();
  }
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await (mode === "binding" ? selectBinding() : saveGrant())) then?.();
  }

  async function refresh() {
    if (!available() || busy) return;
    const request = read = new AbortController();
    busy = true;
    problem = notice = "";
    try {
      const value = await api.management({ signal: request.signal });
      if (request === read && available()) view = value;
    } catch (error) {
      if (request === read && available()) problem = message(error);
    } finally {
      if (request === read) { read = undefined; busy = false; }
    }
  }

  function message(error: unknown) {
    return error instanceof Error ? error.message : "Management Session is unavailable.";
  }

  async function open() {
    if (!available() || busy || view?.unavailable) return;
    busy = true;
    problem = notice = "";
    try {
      const opened = await api.openManagement();
      if (!available()) return;
      view = opened;
      navigateTo(opened.session.session_id);
    } catch (error) {
      if (available()) problem = message(error);
    } finally {
      busy = false;
    }
  }

  function wireGrant(entry: Dtos["ManagementGrantView"]): Grant {
    return { id: entry.id, instance_id: entry.grantee.instance_id, target: entry.target, actions: entry.actions };
  }

  async function apply(session: string, grants: readonly Grant[]): Promise<boolean> {
    if (!view || view.unavailable || busy || !available()) return false;
    const expected = view.profile.cursor;
    const key = JSON.stringify([expected, session, grants]);
    if (prepared?.key !== key) prepared = {
      key, request: { request_id: crypto.randomUUID(), expected, session_id: session, grants },
    };
    busy = true;
    problem = notice = "";
    try {
      const outcome = await api.selectManagement(prepared.request);
      if (!available()) return false;
      view = outcome.current;
      prepared = undefined;
      mode = "list";
      revokeId = undefined;
      notice = outcome.current.profile.cursor.sequence === outcome.receipt.sequence
        ? "Profile updated." : "A newer Profile revision is now active.";
      return true;
    } catch (error) {
      if (available()) problem = message(error);
      return false;
    } finally {
      busy = false;
    }
  }

  function selectBinding(): Promise<boolean> {
    const session = replacement.trim();
    if (!session || session === binding?.session.id) return Promise.resolve(false);
    return apply(session, []);
  }

  function editBinding() {
    replacement = focus.session_id;
    mode = "binding";
    prepared = undefined;
    problem = notice = "";
    snapshot = fields(); leaving = undefined;
  }

  async function listFlows(before?: string) {
    if (!binding || !available()) return;
    list?.abort();
    const request = list = new AbortController();
    const owner = binding.session.id;
    loadingFlows = true;
    problem = "";
    try {
      const {result} = await api.session(owner).flows({ limit: 32, ...(before ? { before } : {}) }, { signal: request.signal });
      if (list !== request || !available() || binding?.session.id !== owner) return;
      flows = [...(before ? flows : []), ...result.instances.filter(row => !row.historical && !row.archived && !row.unavailable)];
      next = result.next ?? undefined;
    } catch (error) {
      if (list === request && available()) problem = message(error);
    } finally {
      if (list === request) { list = undefined; loadingFlows = false; }
    }
  }

  function editGrant(entry?: Dtos["ManagementGrantView"]) {
    editId = entry?.id ?? crypto.randomUUID();
    sourceId = entry?.grantee.instance_id ?? (binding?.session.id === focus.session_id ? focus.instance_id : "");
    targetKind = entry?.target.kind ?? "flow";
    targetSession = entry?.target.kind === "flow" ? entry.target.target.session_id :
      entry?.target.kind === "session" ? entry.target.target : "";
    targetFlow = entry?.target.kind === "flow" ? entry.target.target.instance_id : "";
    actions = [...(entry?.actions ?? [])];
    flows = [];
    next = undefined;
    prepared = undefined;
    mode = "grant";
    problem = notice = "";
    snapshot = fields(); leaving = undefined;
    void listFlows();
  }

  function saveGrant(): Promise<boolean> {
    if (!binding || !editId || !sourceId || !actions.length) return Promise.resolve(false);
    const id = editId;
    const target: Target = targetKind === "all_sessions" ? { kind: targetKind } :
      targetKind === "session" ? { kind: targetKind, target: targetSession.trim() } :
        { kind: targetKind, target: { session_id: targetSession.trim(), instance_id: targetFlow.trim() } };
    const updated = { id, instance_id: sourceId, target, actions };
    const entries = binding.grants.map(entry => entry.id === id ? updated : wireGrant(entry));
    if (!entries.some(entry => entry.id === id)) entries.push(updated);
    return apply(binding.session.id, entries);
  }

  function revoke(id: string) {
    if (binding && revokeId === id) void apply(binding.session.id, binding.grants.filter(entry => entry.id !== id).map(wireGrant));
  }

  function dismiss() {
    list?.abort();
    list = undefined;
    loadingFlows = false;
    mode = "list";
    problem = "";
  }

  function targetLabel(target: Target) {
    switch (target.kind) {
      case "all_sessions": return "All Sessions on this host";
      case "session": return names.sessionLabel(target.target);
      case "flow": return names.flowLabel(target.target);
    }
  }

  onMount(() => {
    void refresh();
    return () => { disposed = true; read?.abort(); list?.abort(); };
  });
</script>

{#if leaving}<LeaveReview what={mode === "binding" ? "this Session choice" : "this grant"} {busy} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; snapshot = fields(); then?.(); }} cancel={() => leaving = undefined}/>{/if}
{#if mode === "binding"}
  <form use:saveShortcut onsubmit={e => { e.preventDefault(); void selectBinding(); }}>
    <fieldset disabled={busy}>
      <legend>Select management Session</legend>
      {#if names.enabled}<SessionPick label="Management Session" bind:value={replacement} disabled={busy}/>
      {:else}<label>Session ID <input required maxlength="36" bind:value={replacement}/></label>{/if}
      <p>This replaces the current binding and removes its explicit cross-Session grants. Active execution continues.</p>
      <div class="actions">
        <button disabled={!replacement.trim() || replacement.trim() === binding?.session.id}>Confirm selection</button>
        <button type="button" onclick={() => leave(dismiss)}>Cancel</button>
      </div>
    </fieldset>
  </form>
{:else if mode === "grant"}
  <form use:saveShortcut onsubmit={e => { e.preventDefault(); void saveGrant(); }}>
    <fieldset disabled={busy}>
      <legend>Management grant</legend>
      <label>Source Flow
        <select bind:value={sourceId} required>
          <option value="">Choose a registered Flow</option>
          {#if sourceId && !flows.some(row => row.flow.instance_id === sourceId)}<option value={sourceId}>{names.flow({ session_id: focus.session_id, instance_id: sourceId }) ?? "Flow"} · {shortId(sourceId)}</option>{/if}
          {#each flows as row (row.flow.instance_id)}
            <option value={row.flow.instance_id}>{row.entry ?? "Flow"} · {shortId(row.flow.instance_id)}</option>
          {/each}
        </select>
      </label>
      {#if next}<button type="button" disabled={loadingFlows} onclick={() => listFlows(next)}>Load older Flows</button>{/if}
      {#if loadingFlows}<p role="status"><WorkMark running/> Reading source Flows…</p>{/if}
      <label>Target
        <select bind:value={targetKind}>
          <option value="flow">One Flow</option>
          <option value="session">One Session</option>
          <option value="all_sessions">All Sessions on this host</option>
        </select>
      </label>
      {#if names.enabled}
        {#if targetKind !== "all_sessions"}<SessionPick label="Target Session" bind:value={targetSession} disabled={busy}/>{/if}
        {#if targetKind === "flow"}<FlowPick label="Target Flow" session={targetSession} bind:value={targetFlow} disabled={busy}/>{/if}
      {:else}
        {#if targetKind !== "all_sessions"}<label>Target Session ID <input required maxlength="36" bind:value={targetSession}/></label>{/if}
        {#if targetKind === "flow"}<label>Target Flow ID <input required maxlength="36" bind:value={targetFlow}/></label>{/if}
      {/if}
      <fieldset>
        <legend>Permissions</legend>
        <div class="permissions">
          {#each Object.entries(permissions) as [action, label]}
            <label><input type="checkbox" value={action as Action} bind:group={actions}/> {label}</label>
          {/each}
        </div>
      </fieldset>
      <div class="actions">
        <button disabled={!sourceId || !actions.length}>Save grant</button>
        <button type="button" onclick={() => leave(dismiss)}>Cancel</button>
      </div>
    </fieldset>
  </form>
{:else}
  <div class="actions">
    <button type="button" disabled={busy} onclick={refresh}>Refresh</button>
    {#if view}
      {#if binding}<button type="button" disabled={busy} onclick={() => navigateTo(binding.session.id)}>Open {binding.session.title}</button>
      {:else}<button type="button" disabled={busy || !!view.unavailable} onclick={open}>Initialize and open</button>{/if}
      <button type="button" disabled={busy || !!view.unavailable} onclick={editBinding}>Select Session</button>
    {/if}
  </div>
  {#if view}
    <p class="muted">Profile {shortId(view.profile.profile_id)} · revision {view.profile.cursor.sequence}</p>
    {#if view.unavailable}<p role="alert">{view.unavailable}</p>{/if}
    {#if binding}
      <p>{binding.session.title} <span class="muted">{shortId(binding.session.id)}</span></p>
      <button type="button" disabled={busy || !!view.unavailable} onclick={() => editGrant()}>Add grant</button>
      {#each binding.grants as grant (grant.id)}
        <details>
          <summary>{targetLabel(grant.target)}</summary>
          <p class="muted">Source {names.flowLabel(grant.grantee)}</p>
          <p>{grant.actions.map(action => permissions[action]).join(" · ")}</p>
          <div class="actions">
            <button type="button" disabled={busy || !!view.unavailable} onclick={() => editGrant(grant)}>Edit grant</button>
            {#if revokeId === grant.id}
              <button type="button" disabled={busy || !!view.unavailable} onclick={() => revoke(grant.id)}>Confirm revocation</button>
              <button type="button" disabled={busy} onclick={() => revokeId = undefined}>Keep grant</button>
            {:else}
              <button type="button" disabled={busy || !!view.unavailable} onclick={() => revokeId = grant.id}>Revoke grant</button>
            {/if}
          </div>
        </details>
      {:else}<p>No explicit cross-Session grants.</p>{/each}
    {:else}<p>No management Session selected.</p>{/if}
  {/if}
{/if}
{#if busy}<p role="status"><WorkMark running/> {mode === "list" ? "Reading Profile…" : "Saving Profile…"}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}

<style>
  fieldset { display: grid; gap: .6lh; min-inline-size: 0; border: 1px solid var(--line); }
  form > fieldset > label { display: grid; gap: .25lh; }
  .actions, .permissions { display: flex; flex-wrap: wrap; gap: .5lh 1ch; }
  .muted { color: var(--muted); }
  details { padding: .4lh 0; border-block-start: 1px solid var(--line); }
  summary { cursor: pointer; }
  summary, p { overflow-wrap: anywhere; }
</style>

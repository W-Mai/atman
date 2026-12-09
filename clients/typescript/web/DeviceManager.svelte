<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import { ClientError } from "../src/index.ts";
  import type { DevicePairing, DeviceView } from "../src/devices.ts";
  import type { DeviceAdmin, DevicePermission, Invitation, InvitationStatus, PairingSession } from "./device-admin.ts";
  import { pairingCode } from "./pairing-code.ts";

  const permissions: Record<DevicePermission, string> = {
    read: "Read only", send: "Read and send", approve: "Read and approve", send_and_approve: "Read, send and approve",
  };
  function describeAccess(scope: DeviceView["scope"]): string {
    return [permissions[scope.permission],
      ...(scope.image_input ? ["Image attachments"] : []),
      ...(scope.inbox_insert ? ["Insert into current turn"] : []),
      ...(scope.execution_control ? ["Stop and recover"] : []),
      ...(scope.interactions ? ["Forms and compaction"] : []),
      ...(scope.live_output ? ["Live output"] : []),
      ...(scope.work_details ? ["Tool details"] : []),
      ...(scope.overview ? ["Overview"] : []),
      ...(scope.model_settings ? ["Model settings"] : []),
      ...(scope.overview_details ? ["Goal, plan, todos and workspace"] : []),
      ...(scope.default_flow ? ["Default Flow"] : []),
      ...(scope.quick_ask ? ["Quick Ask"] : []),
      ...(scope.session_fork ? ["Session Fork"] : []),
      ...(scope.history ? ["History changes"] : []),
    ].join(" · ");
  }
  type Binding = { admin: DeviceAdmin; session: PairingSession | undefined; controller: AbortController };

  let dialog!: HTMLDialogElement;
  let binding = $state.raw<Binding>();
  let devices = $state.raw<DeviceView[]>();
  let pendingInvitations = $state.raw<DevicePairing[]>();
  let confirmation = $state.raw<DeviceView>();
  let pairedDevice = $state.raw<DeviceView>();
  let invitation = $state.raw<Invitation>();
  let expiredPreview: Invitation | undefined;
  let codeUrl = $state<string>();
  let inviteExpiry: ReturnType<typeof setTimeout> | undefined;
  let invitationInput = $state<HTMLInputElement>();
  let deviceNameInput = $state<HTMLInputElement>();
  let name = $state("");
  let permission = $state<DevicePermission>("read");
  let history = $state(false);
  let imageInput = $state(false);
  let inboxInsert = $state(false);
  let executionControl = $state(false);
  let interactions = $state(false);
  let liveOutput = $state(false);
  let workDetails = $state(false);
  let overview = $state(false);
  let modelSettings = $state(false);
  let overviewDetails = $state(false);
  let defaultFlow = $state(false);
  let quickAsk = $state(false);
  let sessionFork = $state(false);
  const canSend = $derived(permission === "send" || permission === "send_and_approve");
  let busy = $state(false);
  let unavailable = $state(false);
  let error = $state("");
  let feedback = $state("");
  const otherInvitations = $derived(
    pendingInvitations?.filter(item => item.id !== invitation?.pending?.id) ?? []
  );

  export function open(admin: DeviceAdmin, session: PairingSession | undefined, signal: AbortSignal): void {
    if (dialog.open || signal.aborted) return;
    const controller = new AbortController();
    binding = { admin, session, controller };
    signal.addEventListener("abort", close, { once: true, signal: controller.signal });
    clearInvitation();
    pendingInvitations = undefined;
    devices = confirmation = pairedDevice = undefined;
    name = error = feedback = "";
    unavailable = busy = false;
    permission = "read";
    history = false;
    imageInput = false;
    inboxInsert = false;
    executionControl = false;
    interactions = false;
    liveOutput = false;
    workDetails = false;
    overview = false;
    modelSettings = false;
    overviewDetails = false;
    defaultFlow = false;
    quickAsk = false;
    sessionFork = false;
    dialog.showModal();
    void refresh();
  }

  function close(): void {
    binding?.controller.abort();
    binding = undefined;
    clearTimeout(inviteExpiry);
    inviteExpiry = undefined;
    pendingInvitations = undefined;
    pairedDevice = undefined;
    clearInvitation();
    if (dialog?.open) dialog.close();
  }
  onDestroy(close);

  function clearInvitation(): void {
    if (codeUrl) URL.revokeObjectURL(codeUrl);
    codeUrl = undefined;
    invitation = undefined;
    expiredPreview = undefined;
  }

  function expireInvitation(): void {
    const owner = binding;
    const preview = invitation;
    clearInvitation();
    feedback = "Invitation expired. Create a new one.";
    if (!owner || !preview?.pending) return;
    expiredPreview = preview;
    void owner.admin.invitationStatus(preview.pending, owner.controller.signal).then(outcome => {
      if (current(owner) && expiredPreview === preview && outcome.state === "paired") publishPairing(preview, outcome);
    }, () => {}).finally(() => {
      if (expiredPreview === preview) expiredPreview = undefined;
    });
  }

  function scheduleExpiry(): void {
    clearTimeout(inviteExpiry);
    inviteExpiry = undefined;
    const now = Date.now();
    if (invitation && Date.parse(invitation.expires_at) <= now) expireInvitation();
    pendingInvitations = pendingInvitations?.filter(item => Date.parse(item.expires_at) > now);
    const deadlines = (pendingInvitations ?? []).map(item => Date.parse(item.expires_at));
    if (invitation) deadlines.push(Date.parse(invitation.expires_at));
    if (deadlines.length > 0) {
      inviteExpiry = setTimeout(scheduleExpiry, Math.min(...deadlines) - now);
    }
  }

  async function newInvitation(): Promise<void> {
    const owner = binding;
    if (!owner) return;
    clearInvitation();
    pairedDevice = undefined;
    imageInput = false;
    inboxInsert = false;
    executionControl = false;
    interactions = false;
    liveOutput = false;
    workDetails = false;
    overview = false;
    modelSettings = false;
    overviewDetails = false;
    defaultFlow = false;
    quickAsk = false;
    sessionFork = false;
    feedback = "";
    await tick();
    if (current(owner)) deviceNameInput?.focus();
  }

  function current(owner: Binding): boolean {
    return binding === owner && dialog.open && !owner.controller.signal.aborted;
  }

  function publishPairing(preview: Invitation, outcome: InvitationStatus): void {
    if ((invitation !== preview && expiredPreview !== preview) || outcome.state === "pending") return;
    pendingInvitations = pendingInvitations?.filter(item => item.id !== preview.pending?.id);
    clearInvitation();
    scheduleExpiry();
    if (outcome.state === "paired") {
      const device = outcome.device;
      devices = [device, ...(devices ?? []).filter(row => row.id !== device.id)];
      pairedDevice = device;
      feedback = "";
    } else feedback = "Invitation already used or expired.";
  }

  $effect(() => {
    const owner = binding;
    const preview = invitation;
    const target = preview?.pending;
    if (!owner || !preview || !target || busy) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([owner.controller.signal, controller.signal]);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let reading = false;
    let pollDelay = 1500;
    const ownsPreview = () => !signal.aborted && !busy && current(owner) && invitation === preview;
    const shouldObserve = () => ownsPreview() && !document.hidden;

    const observe = async (): Promise<void> => {
      if (reading || !shouldObserve()) return;
      reading = true;
      try {
        const outcome = await owner.admin.invitationStatus(target, signal);
        pollDelay = 1500;
        if (ownsPreview()) {
          if (feedback === "Connection interrupted while waiting for pairing — retrying…") feedback = "";
          publishPairing(preview, outcome);
        }
      } catch (failure) {
        if (!ownsPreview()) return;
        if (failure instanceof ClientError && (failure.status === 401 || failure.status === 403)) {
          error = failure.status === 401
            ? "The daemon token is invalid or expired. Reconnect to manage devices."
            : "Not authorized to check pairing status.";
          controller.abort();
        } else if (failure instanceof ClientError && (failure.status === 404 || failure.status === 405)) {
          controller.abort();
        } else {
          feedback = "Connection interrupted while waiting for pairing — retrying…";
          pollDelay = Math.min(pollDelay * 2, 15_000);
        }
      } finally {
        reading = false;
        if (shouldObserve()) timer = setTimeout(() => void observe(), pollDelay);
      }
    };

    document.addEventListener("visibilitychange", () => {
      clearTimeout(timer);
      pollDelay = 1500;
      void observe();
    }, { signal });
    void observe();
    return () => { controller.abort(); clearTimeout(timer); };
  });

  async function refresh(): Promise<void> {
    const owner = binding;
    if (!owner || busy) return;
    busy = true;
    error = "";
    feedback = "Loading devices…";
    confirmation = undefined;
    try {
      const [paired, pending] = await Promise.allSettled([
        owner.admin.list(owner.controller.signal), owner.admin.invitations(owner.controller.signal),
      ]);
      if (!current(owner)) return;
      if (paired.status === "rejected") throw paired.reason;
      devices = paired.value.sort((a, b) => a.label.localeCompare(b.label));
      unavailable = false;
      if (pending.status === "fulfilled") {
        pendingInvitations = pending.value;
        const preview = invitation;
        if (preview?.pending && !pending.value.some(item => item.id === preview.pending?.id)) {
          const observed = await owner.admin.invitationStatus(preview.pending, owner.controller.signal).catch(() => undefined);
          if (!current(owner)) return;
          if (observed) publishPairing(preview, observed);
          else if (invitation === preview) publishPairing(preview, { state: "unavailable" });
        }
        scheduleExpiry();
      } else if (!(pending.reason instanceof ClientError && (pending.reason.status === 404 || pending.reason.status === 405))) {
        error = "Could not load pending invitations.";
      }
    } catch (failure) {
      if (!current(owner)) return;
      unavailable = failure instanceof ClientError && failure.status === 404;
      error = unavailable
        ? "Device access is disabled on this host. Enable it in remote.toml on the standalone daemon."
        : failure instanceof ClientError && failure.status === 401
          ? "The daemon token is invalid or expired. Reconnect to manage devices."
          : failure instanceof Error && failure.message
            ? failure.message
            : "Could not load paired devices.";
    } finally {
      if (current(owner)) {
        busy = false;
        if (feedback === "Loading devices…") feedback = "";
      }
    }
  }

  async function issue(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const owner = binding;
    const label = name.trim();
    if (!owner?.session || !devices || busy || unavailable) return;
    if (!label || new TextEncoder().encode(label).length > 80 || /\p{Cc}/u.test(label)) {
      error = "Enter a device name of at most 80 UTF-8 bytes.";
      return;
    }
    busy = true;
    error = feedback = "";
    clearInvitation();
    try {
      const result = await owner.admin.invite({
        session_id: owner.session.id, permission,
        ...(history ? { history } : {}),
        ...(canSend && imageInput ? { image_input: true } : {}),
        ...(canSend && inboxInsert ? { inbox_insert: true } : {}),
        ...(executionControl ? { execution_control: true } : {}),
        ...(interactions ? { interactions: true } : {}),
        ...(liveOutput ? { live_output: true } : {}),
        ...(workDetails ? { work_details: true } : {}),
        ...(overview ? { overview: true } : {}),
        ...(canSend && modelSettings ? { model_settings: true } : {}),
        ...(overviewDetails ? { overview_details: true } : {}),
        ...(canSend && defaultFlow ? { default_flow: true } : {}),
        ...(canSend && quickAsk ? { quick_ask: true } : {}),
        ...(canSend && sessionFork ? { session_fork: true } : {}),
      }, label, owner.controller.signal);
      if (current(owner)) {
        const remaining = Date.parse(result.expires_at) - Date.now();
        if (remaining <= 0) { expireInvitation(); return; }
        try {
          codeUrl = URL.createObjectURL(pairingCode(result.url));
        } catch {
          // Copying the same link is available if the image cannot be created.
        }
        invitation = result;
        if (result.pending) pendingInvitations = [result.pending, ...(pendingInvitations ?? [])];
        scheduleExpiry();
        feedback = "Invitation created.";
        await tick();
        if (current(owner) && invitation === result) invitationInput?.focus({ preventScroll: true });
      }
    } catch {
      if (current(owner)) error = "Could not get an invitation for this Session.";
    } finally {
      if (current(owner)) busy = false;
    }
  }

  async function cancelInvitation(target: DevicePairing): Promise<void> {
    const owner = binding;
    if (!owner || busy || unavailable) return;
    if (invitation?.pending?.id === target.id) clearInvitation();
    busy = true;
    error = "";
    feedback = "Cancelling invitation…";
    try {
      const cancelled = await owner.admin.cancelInvitation(target, owner.controller.signal);
      if (!current(owner)) return;
      pendingInvitations = pendingInvitations?.filter(item => item.id !== target.id);
      scheduleExpiry();
      feedback = cancelled ? "Invitation cancelled." : "Invitation already used or expired.";
    } catch {
      if (current(owner)) {
        feedback = "";
        error = "Cancellation unconfirmed. Refresh the pending invitations to check.";
      }
    } finally {
      if (current(owner)) busy = false;
    }
  }

  async function revoke(device: DeviceView): Promise<void> {
    const owner = binding;
    if (!owner || confirmation !== device || busy || unavailable) return;
    busy = true;
    error = feedback = "";
    try {
      const result = await owner.admin.revoke(device, owner.controller.signal);
      if (current(owner)) {
        devices = devices?.map(row => row.id === device.id ? result : row);
        confirmation = undefined;
        feedback = "Device access revoked.";
      }
    } catch {
      if (current(owner)) {
        confirmation = undefined;
        error = "Revocation unconfirmed. Refresh the device list to check its status.";
      }
    } finally {
      if (current(owner)) busy = false;
    }
  }

  async function copyLink(): Promise<void> {
    const owner = binding;
    const link = invitation;
    if (!owner || !link) return;
    if (Date.parse(link.expires_at) <= Date.now()) { expireInvitation(); return; }
    try {
      await navigator.clipboard.writeText(link.url);
      if (current(owner) && invitation === link) feedback = "Invitation copied.";
    } catch {
      if (current(owner) && invitation === link) feedback = "Select the invitation link to copy it.";
    }
  }
</script>

<dialog bind:this={dialog} aria-label="Devices" onclose={() => { if (!dialog.open) close(); }}>
  <div class="dialog-form">
    <div class="dialog-heading">
      <h2>Devices</h2>
      <button type="button" class="icon" aria-label="Close" onclick={close}>×</button>
    </div>
    {#if devices && !unavailable}
      {#if pairedDevice}
        <div class="invitation">
          <p role="status"><strong>{pairedDevice.label}</strong> paired.</p>
          <button type="button" onclick={newInvitation}>Pair another device</button>
        </div>
      {:else if invitation}
        <div class="invitation">
          {#if codeUrl}
            <p class="dialog-copy">Scan in Atman under <strong>Pair this device</strong>.</p>
            <img class="pairing-code" src={codeUrl} alt="Pairing invitation QR code" draggable="false" />
          {/if}
          <label>Invitation link <input bind:this={invitationInput} value={invitation.url} readonly onclick={(event) => event.currentTarget.select()} /></label>
          <small>Single use. Expires at <time datetime={invitation.expires_at}>{new Date(invitation.expires_at).toLocaleTimeString()}</time>.</small>
          <div class="invitation-actions">
            <button type="button" disabled={busy} onclick={copyLink}>Copy link</button>
            <button type="button" disabled={busy} onclick={newInvitation}>New invitation</button>
            {#if invitation.pending}
              {@const target = invitation.pending}
              <button type="button" class="danger" disabled={busy} onclick={() => cancelInvitation(target)}>Cancel invitation</button>
            {/if}
          </div>
        </div>
      {:else if binding?.session}
        <form onsubmit={issue}>
          <p class="dialog-copy">Pair a device with <strong>{binding.session.label}</strong></p>
          <label>Device name <input bind:this={deviceNameInput} bind:value={name} autocomplete="off" required maxlength="80" disabled={busy} /></label>
          <label>Access
            <select bind:value={permission} disabled={busy}>
              {#each Object.entries(permissions) as [value, label] (value)}
                <option {value}>{label}</option>
              {/each}
            </select>
          </label>
          {#if canSend}
            <label class="history-scope">
              <input type="checkbox" bind:checked={imageInput} disabled={busy} />
              Send image attachments
            </label>
            <label class="history-scope">
              <input type="checkbox" bind:checked={inboxInsert} disabled={busy} />
              Insert queued messages into the current turn
            </label>
            <label class="history-scope">
              <input type="checkbox" bind:checked={modelSettings} disabled={busy} />
              Change this Session’s model and reasoning
            </label>
            <label class="history-scope">
              <input type="checkbox" bind:checked={defaultFlow} disabled={busy} />
              Set this Session’s default Flow
            </label>
            <label class="history-scope">
              <input type="checkbox" bind:checked={quickAsk} disabled={busy} />
              Start Quick Ask and keep answers as Flows in this Session
            </label>
            <label class="history-scope">
              <input type="checkbox" bind:checked={sessionFork} disabled={busy} />
              Fork this Session and pair the resulting Session on this device
            </label>
          {/if}
          <label class="history-scope">
            <input type="checkbox" bind:checked={executionControl} disabled={busy} />
            Stop and recover turns
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={interactions} disabled={busy} />
            Answer forms and review compaction
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={liveOutput} disabled={busy} />
            See live output and thinking
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={workDetails} disabled={busy} />
            Read tool output, logs, diffs, and usage
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={overview} disabled={busy} />
            See model, context usage, and MCP status
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={overviewDetails} disabled={busy} />
            Read Goal, Plan, Todos and workspace details
          </label>
          <label class="history-scope">
            <input type="checkbox" bind:checked={history} disabled={busy} />
            Revert and restore history, including stopping a reviewed turn
          </label>
          <button type="submit" class="primary" disabled={busy || !name.trim()}>Create invitation</button>
        </form>
      {:else}
        <p class="dialog-copy">Open a Session to create a pairing invitation.</p>
      {/if}
    {/if}
    {#if otherInvitations.length > 0}
      <section aria-label="Pending invitations">
        <h3>Pending invitations</h3>
        <ul>
          {#each otherInvitations as item (item.id)}
            <li>
              <div>
                <strong>{item.label}</strong>
                <small>{describeAccess(item.scope)}</small>
                <small title={item.scope.session_id}>Session {binding?.session?.id === item.scope.session_id
                  ? binding.session.label : item.scope.session_id.slice(0, 8)}
                  · Expires <time datetime={item.expires_at}>{new Date(item.expires_at).toLocaleTimeString()}</time></small>
              </div>
              <button type="button" class="danger" disabled={busy || unavailable}
                aria-label={"Cancel invitation for " + item.label} onclick={() => cancelInvitation(item)}>Cancel</button>
            </li>
          {/each}
        </ul>
      </section>
    {/if}
    <section aria-label="Paired devices" aria-busy={busy}>
      <div class="dialog-heading">
        <h3>Paired devices</h3>
        <button type="button" aria-label="Refresh devices and invitations" disabled={busy} onclick={refresh}>Refresh</button>
      </div>
      {#if devices?.length}
        <ul>
          {#each devices as device (device.id)}
            <li>
              <div>
                <strong>{device.label}</strong>
                <small>{describeAccess(device.scope)} · {device.status}</small>
                <small title={device.scope.session_id}>Session {binding?.session?.id === device.scope.session_id
                  ? binding.session.label : device.scope.session_id.slice(0, 8)}
                  {#if device.status === "active"} · Expires <time datetime={device.expires_at}>{new Date(device.expires_at).toLocaleDateString()}</time>{/if}</small>
              </div>
              {#if confirmation === device}
                <div class="confirmation">
                  <p>Revoke access for {device.label}?</p>
                  <button type="button" disabled={busy} onclick={() => { confirmation = undefined; }}>Cancel</button>
                  <button type="button" class="danger" disabled={busy} onclick={() => revoke(device)}>Revoke access</button>
                </div>
              {:else if device.status === "active"}
                <button type="button" disabled={busy || unavailable} onclick={() => { confirmation = device; }}>Revoke…</button>
              {/if}
            </li>
          {/each}
        </ul>
      {:else if devices}
        <p class="dialog-copy">No paired devices.</p>
      {/if}
    </section>
    {#if error}<p class="dialog-error" role="alert">{error}</p>{/if}
    <p class="status" role="status">{feedback}</p>
  </div>
</dialog>

<style>
  dialog { width: min(32rem, calc(100vw - 2rem)); }
  .dialog-form { gap: 1rem; }
  form, section, .invitation, label { display: grid; gap: .5rem; }
  form > button { justify-self: start; }
  .invitation-actions { display: flex; flex-wrap: wrap; gap: .5rem; }
  .pairing-code { display: block; max-inline-size: min(100%, 15rem); block-size: auto; image-rendering: pixelated; }
  input, select { width: 100%; }
  .history-scope { display: flex; align-items: baseline; }
  .history-scope input { width: auto; }
  h3, p { margin: 0; }
  ul { margin: 0; padding: 0; list-style: none; }
  li { display: flex; gap: .5rem; justify-content: space-between; align-items: start; flex-wrap: wrap; padding: .65rem 0; border-block-start: 1px solid var(--line); }
  small { display: block; color: var(--muted); overflow-wrap: anywhere; }
  .confirmation { width: 100%; }
  .confirmation p { margin-block-end: .3rem; }
  .danger { color: var(--danger); }
  .status:empty { display: none; }
</style>

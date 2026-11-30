<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import { ClientError } from "../src/index.ts";
  import type { DevicePairing, DeviceView } from "../src/devices.ts";
  import type { DeviceAdmin, DevicePermission, Invitation, PairingSession } from "./device-admin.ts";
  import { pairingCode } from "./pairing-code.ts";

  const permissions: Record<DevicePermission, string> = {
    read: "Read only", send: "Read and send", approve: "Read and approve", send_and_approve: "Read, send and approve",
  };
  type Binding = { admin: DeviceAdmin; session: PairingSession | undefined; controller: AbortController };

  let dialog!: HTMLDialogElement;
  let binding = $state.raw<Binding>();
  let devices = $state.raw<DeviceView[]>();
  let pendingInvitations = $state.raw<DevicePairing[]>();
  let confirmation = $state.raw<DeviceView>();
  let invitation = $state.raw<Invitation>();
  let codeUrl = $state<string>();
  let inviteExpiry: ReturnType<typeof setTimeout> | undefined;
  let invitationInput = $state<HTMLInputElement>();
  let deviceNameInput = $state<HTMLInputElement>();
  let name = $state("");
  let permission = $state<DevicePermission>("read");
  let history = $state(false);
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
    devices = confirmation = undefined;
    name = error = feedback = "";
    unavailable = busy = false;
    permission = "read";
    history = false;
    dialog.showModal();
    void refresh();
  }

  function close(): void {
    binding?.controller.abort();
    binding = undefined;
    clearTimeout(inviteExpiry);
    inviteExpiry = undefined;
    pendingInvitations = undefined;
    clearInvitation();
    if (dialog?.open) dialog.close();
  }
  onDestroy(close);

  function clearInvitation(): void {
    if (codeUrl) URL.revokeObjectURL(codeUrl);
    codeUrl = undefined;
    invitation = undefined;
  }

  function expireInvitation(): void {
    clearInvitation();
    feedback = "Invitation expired. Create a new one.";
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
    feedback = "";
    await tick();
    if (current(owner)) deviceNameInput?.focus();
  }

  function current(owner: Binding): boolean {
    return binding === owner && dialog.open && !owner.controller.signal.aborted;
  }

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
        if (invitation?.pending && !pending.value.some(item => item.id === invitation?.pending?.id)) {
          clearInvitation();
          feedback = "Invitation already used or expired.";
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
      const result = await owner.admin.invite(owner.session.id, label, permission, history, owner.controller.signal);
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
      {#if invitation}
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
                <small>{permissions[item.scope.permission]}{#if item.scope.history} · History changes{/if}</small>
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
                <small>{permissions[device.scope.permission]}{#if device.scope.history} · History changes{/if} · {device.status}</small>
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

import { requestJson, transportSettings } from "../src/client.ts";
import { canonicalUuid } from "../src/cursor.ts";
import { deviceInvitationOrigin, devicePairing, deviceView, type DevicePairing, type DeviceView } from "../src/devices.ts";

export type DevicePermission = DeviceView["scope"]["permission"];
export type PairingSession = Readonly<{ id: string; label: string }>;
export type Invitation = Readonly<{ url: string; expires_at: string; pending?: DevicePairing }>;
export type InvitationStatus = { state: "pending" | "unavailable" } | { state: "paired"; device: DeviceView };

export function deviceAdmin(token: string, origin = location.origin) {
  const transport = transportSettings({ maxResponseBytes: 256 * 1024 });
  function request(path: string, method: "GET" | "POST" | "DELETE", signal: AbortSignal, body?: object) {
    const headers = new Headers({ Authorization: "Bearer " + token });
    if (body !== undefined) headers.set("Content-Type", "application/json");
    return requestJson(transport, origin + "/devices" + path, {
      method, headers, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    }, { signal }, method === "GET" ? "not_applicable" : "unknown");
  }

  return {
    async list(signal: AbortSignal): Promise<DeviceView[]> {
      const reply = await request("", "GET", signal);
      if (!Array.isArray(reply)) throw new Error("Expected a device list.");
      return reply.map(deviceView);
    },
    async invitations(signal: AbortSignal): Promise<DevicePairing[]> {
      const reply = await request("/invite", "GET", signal);
      if (!Array.isArray(reply)) throw new Error("Expected a list of pending invitations.");
      return reply.map(devicePairing);
    },
    async invite(session: string, label: string, permission: DevicePermission, history: boolean, signal: AbortSignal): Promise<Invitation> {
      const scope = { session_id: session, permission, ...(history ? { history } : {}) };
      const reply = await request("/invite", "POST", signal, { label, scope });
      const value = reply as Partial<Invitation & { id: string }> | null;
      if (typeof value?.url !== "string" || typeof value.expires_at !== "string" ||
          !Number.isFinite(Date.parse(value.expires_at))) throw new Error("Expected a pairing invitation.");
      deviceInvitationOrigin(value.url);
      const pending = value.id === undefined ? undefined : devicePairing(value);
      if (pending && (pending.scope.session_id !== canonicalUuid(session) || pending.scope.permission !== permission ||
          !!pending.scope.history !== history || pending.label !== label)) {
        throw new Error("Invitation differs from the requested device access.");
      }
      return { url: value.url, expires_at: value.expires_at, ...(pending ? { pending } : {}) };
    },
    async cancelInvitation(invitation: DevicePairing, signal: AbortSignal): Promise<boolean> {
      const id = canonicalUuid(invitation.id);
      const reply = await request("/invite/" + id, "DELETE", signal) as { id?: unknown; revoked?: unknown } | null;
      if (reply?.id !== id || typeof reply.revoked !== "boolean") throw new Error("Expected an invitation cancellation receipt.");
      return reply.revoked;
    },
    async invitationStatus(invitation: DevicePairing, signal: AbortSignal): Promise<InvitationStatus> {
      const id = canonicalUuid(invitation.id);
      const reply = await request("/invite/" + id, "GET", signal) as
        { id?: unknown; state?: unknown; device?: unknown } | null;
      if (reply?.id === id) {
        if (reply.state === "pending" || reply.state === "unavailable") return { state: reply.state };
        if (reply.state === "paired") {
          const device = deviceView(reply.device);
          if (invitation.label === device.label && invitation.scope.session_id === device.scope.session_id &&
              invitation.scope.permission === device.scope.permission &&
              !!invitation.scope.history === !!device.scope.history) return { state: "paired", device };
        }
      }
      throw new Error("Expected a pairing status for this invitation.");
    },
    async revoke(expected: DeviceView, signal: AbortSignal): Promise<DeviceView> {
      const result = deviceView(await request("/" + expected.id, "DELETE", signal));
      if (result.id !== expected.id || result.scope.session_id !== expected.scope.session_id ||
          result.scope.permission !== expected.scope.permission || !!result.scope.history !== !!expected.scope.history ||
          result.status !== "revoked") {
        throw new Error("Unexpected response from the device host.");
      }
      return result;
    },
  };
}

export type DeviceAdmin = ReturnType<typeof deviceAdmin>;

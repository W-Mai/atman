import { requestJson, transportSettings } from "../src/client.ts";
import { canonicalUuid } from "../src/cursor.ts";
import { deviceInvitationOrigin, devicePairing, deviceView, sameDeviceScope, type DevicePairing, type DeviceView } from "../src/devices.ts";

export type DevicePermission = DeviceView["scope"]["permission"];
export type PairingSession = Readonly<{ id: string; label: string }>;
export type Invitation = Readonly<{ url: string; expires_at: string; pending?: DevicePairing }>;
export type InvitationStatus = { state: "pending" | "unavailable" } | { state: "paired"; device: DeviceView };

export function deviceAdmin(token: string, origin = new URL("./", location.href).href, onUnauthorized?: () => void) {
  const root = origin.endsWith("/") ? origin.slice(0, -1) : origin;
  const transport = transportSettings({
    maxResponseBytes: 256 * 1024,
    fetch: async (input, init) => {
      const response = await fetch(input, init);
      if (response.status === 401) onUnauthorized?.();
      return response;
    },
  });
  function request(path: string, method: "GET" | "POST" | "DELETE", signal: AbortSignal, body?: object) {
    const headers = new Headers({ Authorization: "Bearer " + token });
    if (body !== undefined) headers.set("Content-Type", "application/json");
    return requestJson(transport, root + "/devices" + path, {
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
    async invite(scope: DeviceView["scope"], label: string, signal: AbortSignal): Promise<Invitation> {
      scope = { ...scope, session_id: canonicalUuid(scope.session_id) };
      const reply = await request("/invite", "POST", signal, { label, scope });
      const value = reply as Partial<Invitation & { id: string }> | null;
      if (typeof value?.url !== "string" || typeof value.expires_at !== "string" ||
          !Number.isFinite(Date.parse(value.expires_at))) throw new Error("Expected a pairing invitation.");
      deviceInvitationOrigin(value.url);
      const pending = value.id === undefined ? undefined : devicePairing(value);
      if (pending ? !sameDeviceScope(pending.scope, scope) || pending.label !== label
        : scope.image_input || scope.execution_control || scope.interactions || scope.live_output ||
          scope.work_details || scope.inbox_insert || scope.overview || scope.model_settings ||
          scope.overview_details || scope.default_flow || scope.quick_ask || scope.session_fork) {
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
          if (invitation.label === device.label && sameDeviceScope(invitation.scope, device.scope)) return { state: "paired", device };
        }
      }
      throw new Error("Expected a pairing status for this invitation.");
    },
    async revoke(expected: DeviceView, signal: AbortSignal): Promise<DeviceView> {
      const result = deviceView(await request("/" + expected.id, "DELETE", signal));
      if (result.id !== expected.id || !sameDeviceScope(result.scope, expected.scope) || result.status !== "revoked") {
        throw new Error("Unexpected response from the device host.");
      }
      return result;
    },
  };
}

export type DeviceAdmin = ReturnType<typeof deviceAdmin>;

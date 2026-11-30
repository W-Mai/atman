import { requestJson, transportSettings } from "../src/client.ts";
import { deviceInvitationOrigin, deviceView, type DeviceView } from "../src/devices.ts";

export type DevicePermission = DeviceView["scope"]["permission"];
export type PairingSession = Readonly<{ id: string; label: string }>;
export type Invitation = Readonly<{ url: string; expires_at: string }>;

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
    async invite(session: string, label: string, permission: DevicePermission, history: boolean, signal: AbortSignal): Promise<Invitation> {
      const scope = { session_id: session, permission, ...(history ? { history } : {}) };
      const reply = await request("/invite", "POST", signal, { label, scope });
      const value = reply as Partial<Invitation> | null;
      if (typeof value?.url !== "string" || typeof value.expires_at !== "string" ||
          !Number.isFinite(Date.parse(value.expires_at))) throw new Error("Expected a pairing invitation.");
      deviceInvitationOrigin(value.url);
      return { url: value.url, expires_at: value.expires_at };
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

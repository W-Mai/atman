import { requestJson, transportSettings } from "../src/client.ts";

export interface HostEntry {
  readonly alias: string;
  readonly endpoint: string;
  readonly token_env: string;
  readonly token_present: boolean;
}

export interface HostCatalogSnapshot {
  readonly hosts: ReadonlyArray<HostEntry>;
  readonly errors: Readonly<Record<string, string>>;
}

export interface HostTestResult {
  readonly ok: boolean;
  readonly latency_ms: number;
  readonly protocol_revision?: number;
  readonly schema_revision?: number;
  readonly sessions?: number;
  readonly error?: string;
}

export interface ScannedSshHost {
  readonly alias: string;
  readonly suggested_alias: string;
  readonly endpoint: string;
  readonly hostname?: string;
  readonly user?: string;
  readonly port?: number;
  readonly proxy_jump?: string;
  readonly source: string;
  readonly registered_as?: string;
}

export function hostCatalogApi(token: string, baseUrl: string, onUnauthorized?: () => void) {
  const root = baseUrl.endsWith("/") ? baseUrl.slice(0, -1) : baseUrl;
  const transport = transportSettings({
    maxResponseBytes: 256 * 1024,
    fetch: async (input, init) => {
      const response = await fetch(input, init);
      if (response.status === 401) onUnauthorized?.();
      return response;
    },
  });

  function send(path: string, method: "GET" | "POST" | "DELETE", signal?: AbortSignal, body?: object) {
    const headers = new Headers({ Authorization: "Bearer " + token });
    if (body !== undefined) headers.set("Content-Type", "application/json");
    return requestJson(
      transport,
      `${root}/hosts${path}`,
      { method, headers, ...(body === undefined ? {} : { body: JSON.stringify(body) }) },
      signal ? { signal } : {},
      method === "GET" ? "not_applicable" : "unknown",
    );
  }

  return {
    async list(signal?: AbortSignal): Promise<HostCatalogSnapshot> {
      return await send("", "GET", signal) as HostCatalogSnapshot;
    },
    async save(
      entry: { alias: string; endpoint: string; token_env: string },
      expected?: { alias: string; endpoint: string; token_env: string },
      signal?: AbortSignal,
    ): Promise<HostCatalogSnapshot> {
      return await send("", "POST", signal, {
        ...(expected ? { expected } : {}),
        entry,
      }) as HostCatalogSnapshot;
    },
    async remove(alias: string, signal?: AbortSignal): Promise<HostCatalogSnapshot> {
      return await send(`/${encodeURIComponent(alias)}`, "DELETE", signal) as HostCatalogSnapshot;
    },
    async test(alias: string, signal?: AbortSignal): Promise<HostTestResult> {
      return await send(`/${encodeURIComponent(alias)}/test`, "POST", signal) as HostTestResult;
    },
    async scanSsh(signal?: AbortSignal): Promise<ReadonlyArray<ScannedSshHost>> {
      return await send("/ssh-config", "GET", signal) as ReadonlyArray<ScannedSshHost>;
    },
  };
}

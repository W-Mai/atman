import type { AtmanClient, Dtos, RequestOptions } from "../src/index.ts";

export interface ProviderLoginFlow {
  startProviderLogin?: (scope: string, request_id: string, name: string, options?: RequestOptions) => Promise<{
    attempt?: Dtos["ProviderLoginAttempt"] | null;
  }>;
  providerLoginStatus?: (scope: string, options?: RequestOptions) => Promise<{
    attempt?: Dtos["ProviderLoginAttempt"] | null;
  }>;
}

export interface ProviderManagerFlow extends ProviderLoginFlow {
  providers: (query?: string, offset?: number, options?: RequestOptions) => Promise<Dtos["ProviderCatalog"]>;
  editProvider: (scope: string, revision: string, name: string, change: Dtos["ProviderChange"], options?: RequestOptions) => Promise<unknown>;
  testProvider?: (scope: string, revision: string, name: string, draft: Dtos["ProviderDraft"], options?: RequestOptions) => Promise<{
    status: Dtos["ModelProbeStatus"];
  }>;
  manageProviderAccount?: (scope: string, row: Dtos["ProviderRow"], action: Dtos["AccountAction"], options?: RequestOptions) => Promise<{
    refreshed_models?: number | null;
  }>;
}

export interface ModelDefinitionsFlow {
  modelDefinitions: (section: Dtos["DefinitionSection"], query?: string, offset?: number, options?: RequestOptions) => Promise<Dtos["ModelDefinitionsCatalog"]>;
  editModelDefinition: (scope: string, revision: string, change: Dtos["ModelDefinitionChange"], options?: RequestOptions) => Promise<unknown>;
  testModelDraft?: (draft: Omit<Dtos["ModelProbeRequest"], "flow" | "request_id">, options?: RequestOptions) => Promise<{
    status: Dtos["ModelProbeStatus"];
  }>;
  composer?: (request: { catalog_query?: string }, options?: RequestOptions) => Promise<{
    result: Pick<Dtos["FlowComposerResponse"], "catalog">;
  }>;
}

export interface McpSettingsFlow {
  mcpConfig: (query?: string, offset?: number, options?: RequestOptions) => Promise<Dtos["McpConfigCatalog"]>;
  editMcpConfig: (scope: string, original: string, revision: string | null, change: Dtos["McpConfigChange"], options?: RequestOptions) => Promise<unknown>;
  testMcp?: (scope: string, name: string, revision: string, options?: RequestOptions) => Promise<{ tools: number }>;
}

export interface MediaSettingsFlow {
  mediaSettings: (options?: RequestOptions) => Promise<Dtos["MediaCatalog"]>;
  editMediaSettings: (scope: string, revision: string, change: Dtos["MediaChange"], options?: RequestOptions) => Promise<{
    warnings?: ReadonlyArray<string>;
  }>;
}

export type HostSettingsFlow = ProviderManagerFlow & ModelDefinitionsFlow & McpSettingsFlow & MediaSettingsFlow;

export type HostSettingsTarget = {
  api: AtmanClient;
  providers: boolean;
  providerAccount: boolean;
  definitions: boolean;
  mcpConfig: boolean;
  mediaSettings: boolean;
  catalogChanged: () => void;
  current: () => boolean;
};

/** Adapts `AtmanClient`'s host-level settings RPCs to the shared settings panel components. */
export function createHostSettingsFlow(api: AtmanClient): HostSettingsFlow {
  return {
    async providers(query = "", offset = 0, options: RequestOptions = {}) {
      const page = await api.hostSettings({ section: "providers", query, offset }, options);
      if (page.section !== "providers") throw new Error("Host returned unexpected settings section");
      return page.catalog;
    },
    editProvider(scope, revision, name, change, options = {}) {
      return api.editHostProvider({ scope, revision, name, change }, options);
    },
    manageProviderAccount(scope, row, action, options = {}) {
      const account = row.account;
      if (row.source !== "sign_in" || !account) throw new Error("Select a signed-in account first");
      return api.manageHostProviderAccount({ scope, id: account.id, revision: account.revision, action }, options);
    },
    async modelDefinitions(section, query = "", offset = 0, options: RequestOptions = {}) {
      const page = await api.hostSettings({ section, query, offset }, options);
      if (page.section !== section) throw new Error("Host returned unexpected settings section");
      return page.catalog;
    },
    editModelDefinition(scope, revision, change, options = {}) {
      return api.editHostModelDefinitions({ scope, revision, change }, options);
    },
    async mcpConfig(query = "", offset = 0, options: RequestOptions = {}) {
      const page = await api.hostSettings({ section: "mcp", query, offset }, options);
      if (page.section !== "mcp") throw new Error("Host returned unexpected settings section");
      return page.catalog;
    },
    editMcpConfig(scope, original, revision, change, options = {}) {
      return api.editHostMcp({ scope, original, expected_revision: revision, change }, options);
    },
    async mediaSettings(options: RequestOptions = {}) {
      const page = await api.hostSettings({ section: "media", query: "", offset: 0 }, options);
      if (page.section !== "media") throw new Error("Host returned unexpected settings section");
      return page.catalog;
    },
    editMediaSettings(scope, revision, change, options = {}) {
      return api.editHostMedia({ scope, revision, change }, options);
    },
  };
}

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { AtmanClient } from "../src/index.ts";
import { createHostSettingsFlow } from "../web/host-settings.ts";

test("createHostSettingsFlow routes host settings reads and edits without a Flow", async () => {
  const calls: { method: string; arg: unknown }[] = [];
  const fakeApi = {
    async hostSettings(req: { section: string; query: string; offset: number }) {
      calls.push({ method: "hostSettings", arg: req });
      if (req.section === "media") {
        return {
          section: "media",
          catalog: { scope: "s".repeat(64), revision: "r".repeat(64), providers: [], problems: [], sections: [], video_example: {} },
        };
      }
      return {
        section: req.section,
        catalog: { scope: "s".repeat(64), revision: "r".repeat(64), query: req.query, offset: req.offset, total: 0, rows: [], types: ["openai-compat"], presets: [] },
      };
    },
    async editHostProvider(req: unknown) {
      calls.push({ method: "editHostProvider", arg: req });
      return { scope: "s".repeat(64), observed_revision: "r".repeat(64), name: "openai" };
    },
    async manageHostProviderAccount(req: unknown) {
      calls.push({ method: "manageHostProviderAccount", arg: req });
      return { request: req, refreshed_models: null };
    },
    async editHostModelDefinitions(req: unknown) {
      calls.push({ method: "editHostModelDefinitions", arg: req });
      return { scope: "s".repeat(64), observed_revision: "r".repeat(64), name: "smart" };
    },
    async editHostMcp(req: unknown) {
      calls.push({ method: "editHostMcp", arg: req });
      return { scope: "s".repeat(64), original: "docs", name: "docs" };
    },
    async editHostMedia(req: unknown) {
      calls.push({ method: "editHostMedia", arg: req });
      return { scope: "s".repeat(64), kind: "image", warnings: [] };
    },
  } as unknown as AtmanClient;

  const flow = createHostSettingsFlow(fakeApi);
  await flow.providers("open", 0);
  await flow.editProvider("s".repeat(64), "r".repeat(64), "openai", { kind: "remove" });
  await flow.modelDefinitions("models", "", 0);
  await flow.editModelDefinition("s".repeat(64), "r".repeat(64), { kind: "remove_alias", name: "smart" });
  await flow.mcpConfig("doc", 0);
  await flow.editMcpConfig("s".repeat(64), "docs", null, { kind: "remove" });
  await flow.mediaSettings();
  await flow.editMediaSettings("s".repeat(64), "r".repeat(64), { action: "remove", kind: "image" });

  expect(calls.map((c) => c.method)).toEqual([
    "hostSettings",
    "editHostProvider",
    "hostSettings",
    "editHostModelDefinitions",
    "hostSettings",
    "editHostMcp",
    "hostSettings",
    "editHostMedia",
  ]);

  expect(() => flow.manageProviderAccount?.("s".repeat(64), {
    name: "p", source: "config", kind: "openai", status: "enabled",
  } as never, "refresh")).toThrow("Select a signed-in account first");
});

test("ComposerSettings guides users to Manage providers when no models exist on the host", () => {
  const source = readFileSync(new URL("../web/ComposerSettings.svelte", import.meta.url), "utf8");
  expect(source).toContain("No models configured on this host.");
  expect(source).toContain("Manage providers");
  expect(source).toContain("openProviders");
});

test("HostSettingsWindow floats above the workspace without triggering .has-panel-window", () => {
  const source = readFileSync(new URL("../web/HostSettingsWindow.svelte", import.meta.url), "utf8");
  expect(source).not.toContain("has-panel-window");
  expect(source).toContain("z-index: 5");
});

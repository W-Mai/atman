import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { HIDDEN, safeText } from "../web/tool-safe.ts";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

test("the overview and the MCP browser show why a server is not connected, through the page's own text cleaning", () => {
  expect(read("OverviewPanel.svelte")).toContain("{#if server.message}");
  expect(read("OverviewPanel.svelte")).toContain("safeText(server.message.text)");
  expect(read("McpBrowser.svelte")).toContain("{#if item.message}");
  expect(read("McpBrowser.svelte")).toContain("safeText(item.message.text)");
  // The daemon masks the reason; the page cleans and masks it again, so one missed layer is not a leak.
  const shown = safeText("connect failed \u001b[31mred\u001b[0m https://u:hunter2@mcp.example/sse?token=abc123");
  expect(shown).not.toContain("hunter2");
  expect(shown).not.toContain("abc123");
  expect(shown).not.toContain("\u001b");
  expect(shown).toContain(HIDDEN);
});

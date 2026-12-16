import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { deriveLandingSessionTitle } from "../web/landing-title.ts";

test("deriveLandingSessionTitle extracts a clean bounded single-line title", () => {
  expect(deriveLandingSessionTitle("   ")).toBe("New Session");
  expect(deriveLandingSessionTitle("# Explore crate architecture\nAnd check tests")).toBe("Explore crate architecture");
  expect(deriveLandingSessionTitle("1.   Fix   duplicate   rows  in sidebar")).toBe("Fix duplicate rows in sidebar");
  const longPrompt = "A".repeat(60);
  expect(deriveLandingSessionTitle(longPrompt)).toBe("A".repeat(47) + "…");
});

test("LandingConsole exposes immediate chat-first workspace selection, setup guidance, and starter prompts", () => {
  const landing = readFileSync(new URL("../web/LandingConsole.svelte", import.meta.url), "utf8");
  expect(landing).toContain("No model provider configured");
  expect(landing).toContain("Manage providers");
  expect(landing).toContain("Browse folders…");
  expect(landing).toContain("Start Session and send");

  const workspace = readFileSync(new URL("../web/workspace.ts", import.meta.url), "utf8");
  const draftForSlice = workspace.slice(workspace.indexOf("draftFor:"), workspace.indexOf("console:"));
  expect(draftForSlice).toContain("pendingInitialPrompts.delete");
  expect(draftForSlice).toContain("input.sendCurrent()");
});

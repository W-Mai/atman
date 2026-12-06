import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

/**
 * The guards live inside Svelte components, which no unit test mounts. These checks read the sources so
 * that removing a guard, a key gate or a fallback fails a test instead of passing quietly.
 */
const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

test("every editor asks before unsaved edits are lost", () => {
  const editors: [string, RegExp][] = [
    ["ManagementPanel.svelte", /export function leave\(then: \(\) => void\) \{\s*if \(mode !== "list" && changed\(snapshot, fields\(\)\)\) leaving = then; else then\(\);/],
    ["WatcherEditor.svelte", /export function leave\(then: \(\) => void\) \{\s*if \(.*changed\(/],
    ["McpSettings.svelte", /export function leave\(then: \(\) => void\) \{\s*if \(editing && !removing && changed\(snapshot, fields\(\)\)\) leaving = then; else then\(\);/],
    ["KnowledgeBrowser.svelte", /export function leave\(then: \(\) => void\) \{\s*if \(.*changed\(/],
    ["ModelDefinitions.svelte", /export function leave\(then: \(\) => void\) \{\s*if \(editing && !review && changed\(base, fields\(\)\)\) leaving = then; else then\(\);/],
  ];
  for (const [name, guard] of editors) {
    const source = read(name);
    expect(source, name).toMatch(guard);
    expect(source, name).toContain("<LeaveReview");
  }
  // Goal editing lives in the panel window itself.
  expect(read("OperatorPanels.svelte")).toContain('if (goalDirty()) leaving = then;');
  expect(read("OperatorPanels.svelte")).toContain("const goalDirty = () => mode === \"goal\" && edit && text !== (panel?.goal?.objective.text ?? \"\");");
});

test("the watcher list and the MCP catalog switch route through the editor's guard", () => {
  expect(read("WatcherDirectory.svelte")).toContain("if (editor && editorPage) editorPage.leave(then); else then();");
  expect(read("McpBrowser.svelte")).toContain("if (configuring && settings) settings.leave(then); else then();");
  expect(read("McpBrowser.svelte")).toContain("if (configuring) leave(() => { configuring = false; select(); })");
});

test("the leave review saves only when the save worked, and its default button is Save with s, d and Esc keys", () => {
  for (const name of ["ManagementPanel.svelte", "McpSettings.svelte", "ModelDefinitions.svelte"])
    expect(read(name), name).toMatch(/if \(await [\w()?: "=]+\) then\?\.\(\);/);
  expect(read("OperatorPanels.svelte")).toContain("if (await saveGoal()) then?.();");
  expect(read("LeaveReview.svelte")).toContain("[s] Save");
  expect(read("LeaveReview.svelte")).toContain("[d] Discard");
  expect(read("LeaveReview.svelte")).toContain("[Esc] Cancel");
});

test("approval keys ignore dialogs and need a complete request; the compact review claims its own a and d", () => {
  const review = read("ApprovalReview.svelte");
  expect(review).toContain('document.querySelector("dialog:modal")');
  expect(review).toContain('if (target?.closest("dialog")) return;');
  expect(review).toContain("let canAllow = $derived(view.canDecide && !incomplete);");
  expect(review).toContain("function allow() { if (canAllow) issue(view, allowAction); }");
  const panel = read("InteractionPanel.svelte");
  expect(panel).toContain('if (event.target instanceof Element && event.target.closest("input, textarea, select, [contenteditable]")) return;');
  expect(panel).toContain('if (event.key !== "a" && event.key !== "d") return;');
});

test("model groups fold with aria-expanded and the default model carries a label", () => {
  const models = read("ModelDefinitions.svelte");
  expect(models).toContain('class="group-head" aria-expanded={open}');
  expect(models).toContain('aria-label={isDefaultModel(row, smart) ? "Default model" : undefined}');
});

test("pickers clear the Flow when the Session changes and Management and Watchers fall back to text where names are unavailable", () => {
  expect(read("FlowPick.svelte")).toContain("$effect(");
  expect(read("ManagementPanel.svelte")).toContain("{#if names.enabled}");
  expect(read("WatcherEditor.svelte")).toContain("{#if names.enabled}");
  expect(read("ManagementPanel.svelte")).toMatch(/\{:else\}[\s\S]{0,400}<input/);
  expect(read("WatcherEditor.svelte")).toMatch(/\{:else\}[\s\S]{0,400}<input/);
});

test("the page Esc leaves fields and modal dialogs alone, and the panel window keeps the palette working", () => {
  const panels = read("OperatorPanels.svelte");
  expect(panels).toContain("document.querySelector(\"dialog:modal\")");
  expect(panels).toContain('event.target.closest("input, textarea, select, [contenteditable]")');
  expect(read("Workbench.svelte")).toContain('document.querySelector("dialog[open]:not(.panel-window)")');
});

test("a narrow screen gives the panel window the full width but keeps the composer and the approval review visible below it", () => {
  const css = read("shell.css");
  expect(css).toMatch(/^\.shell\.has-panel-window \.workspace \{ z-index: 5; \}/m);
  expect(read("OperatorPanels.svelte")).toMatch(/@media \(width < 936px\) \{\s*dialog\.panel-window \{ inset: var\(--bar-height\) 0 var\(--panel-bottom, 0px\) 0; inline-size: auto;/);
});

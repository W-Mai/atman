import { writable } from "svelte/store";

import type { FormulaRenderer } from "./conversation-markdown.ts";

export const formulaRenderer = writable<FormulaRenderer>();
let loading: Promise<FormulaRenderer | undefined> | undefined;
export function loadFormulaRenderer() {
  // Only load the KaTeX engine when a message actually contains math syntax.
  loading ??= import("katex").then(({ default: engine }) => {
    const render: FormulaRenderer = (tex, options) => engine.renderToString(tex, options);
    formulaRenderer.set(render);
    return render;
  })
    .catch(() => { loading = undefined; return undefined; });
  return loading;
}

const key = "atman.ui.formulas";
export const renderFormulas = writable(true, set => {
  try { set(localStorage.getItem(key) !== "raw"); } catch { /* Use this window's preference. */ }
  const sync = (event: StorageEvent) => {
    if (event.key === key || event.key === null) set(event.newValue !== "raw");
  };
  window.addEventListener("storage", sync);
  return () => window.removeEventListener("storage", sync);
});

export function setFormulaDisplay(render: boolean) {
  renderFormulas.set(render);
  try { localStorage.setItem(key, render ? "rendered" : "raw"); } catch { /* Storage is optional. */ }
}

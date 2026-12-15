import type { Row } from "./live-projection.ts";
import { resolveTool } from "./tool-card.ts";
import { resultFailure } from "./tool-status.ts";

/** A recorded tool result that failed, by the same rule as the status on its row. */
export type Problem = Readonly<{
  /** Unit key and part index: the same key is on the result in the page. */
  key: string;
  /** The Work row (or other row) that holds it, so a folded Work can be opened. */
  row: string;
  tool: string | undefined;
  reason: string;
}>;

export type Filter = "all" | "problems";

export const problemKey = (unit: string, part: number) => `${unit}:${part}`;

/** Every failed result in the rows, in reading order. */
export function collectProblems(rows: readonly Row[]): Problem[] {
  const found: Problem[] = [];
  for (const row of rows) {
    if (row.kind === "delivery") continue;
    const names = new Map<string, string>();
    for (const unit of row.units) for (const part of unit.parts)
      if (part.kind === "tool_call" && part.approval_key) names.set(part.approval_key, part.name);
    for (const unit of row.units) for (const [index, part] of unit.parts.entries()) {
      if (part.kind !== "tool_result") continue;
      const tool = resolveTool(part.call_key ? names.get(part.call_key) : undefined, part.preview, part.tool);
      const reason = resultFailure(tool, part);
      if (reason !== undefined) found.push({ key: problemKey(unit.key, index), row: row.key, tool, reason });
    }
  }
  return found;
}

/** The problem after (or before) the current one, wrapping round; the first one when nothing is current. */
export function stepProblem(problems: readonly Problem[], current: string | undefined, direction: 1 | -1 = 1): Problem | undefined {
  if (problems.length === 0) return undefined;
  const at = problems.findIndex(problem => problem.key === current);
  if (at < 0) return direction === 1 ? problems[0] : problems.at(-1);
  return problems[(at + direction + problems.length) % problems.length];
}

const TYPING = 'input, textarea, select, [contenteditable], [role="textbox"], [role="combobox"], [role="listbox"], [role="menu"]';

/**
 * Where an `n` pressed anywhere on the page lands: a field or menu keeps its letters, and a dialog, a modal
 * or an open approval review keeps its own keys. `page` is the document.
 */
export function nextKeyContext(target: Pick<Element, "closest">, page: Pick<Document, "querySelector">): { editable: boolean; blocked: boolean } {
  return {
    editable: !!target.closest(TYPING),
    blocked: !!target.closest("dialog") || !!page.querySelector("dialog:modal, [data-approval-review]"),
  };
}

/** `n` moves to the next problem, from the page only: not from a field, not with a modifier, not while a review or dialog owns the key. */
export function isNextKey(event: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey" | "isComposing">, context: { editable: boolean; blocked: boolean }): boolean {
  return event.key === "n" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && !event.isComposing && !context.editable && !context.blocked;
}

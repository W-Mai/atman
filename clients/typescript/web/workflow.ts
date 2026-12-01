import type { Dtos } from "../src/index.ts";

export type WorkflowReview = (id: string) => ((trigger: HTMLButtonElement) => void) | undefined;

export type WorkflowObservation = Readonly<{
  animateMetrics: boolean;
  key: string;
  locator: Dtos["ConversationUsageLocator"];
  read: (request: Dtos["ReadConversationWorkflowRequest"], signal: AbortSignal) => Promise<Dtos["ReadConversationWorkflowResponse"]>;
}>;

type Node = Dtos["ConversationWorkflowNode"];
type Block = { row: Node } | { lanes: Node[][]; baseDepth: number; join: boolean };

// The host supplies TUI disclosure rows. A lane only exists for 2–4 recorded sibling branches.
export function workflowBlocks(rows: readonly Node[], collapsed: ReadonlySet<string>, lanes: boolean): Block[] {
  const visible: Node[] = [];
  let hiddenBelow = Infinity;
  for (const row of rows) {
    if (row.depth > hiddenBelow) continue;
    hiddenBelow = collapsed.has(row.id) && !row.completed_group ? row.depth : Infinity;
    visible.push(row);
  }
  const blocks: Block[] = [];
  for (let i = 0; i < visible.length; i++) {
    const row = visible[i]!;
    blocks.push({ row });
    if (!lanes || visible[i + 1]?.kind !== "Branch" || visible[i + 1]?.depth !== row.depth + 1) continue;
    const columns: Node[][] = [];
    let end = i + 1;
    for (; end < visible.length && visible[end]!.depth > row.depth; end++) {
      const child = visible[end]!;
      if (child.depth === row.depth + 1) {
        if (child.kind !== "Branch") break;
        columns.push([]);
      }
      columns.at(-1)!.push(child);
    }
    if (columns.length < 2 || columns.length > 4 || (visible[end]?.depth ?? 0) > row.depth) continue;
    blocks.push({ lanes: columns, baseDepth: row.depth + 1, join: row.kind === "Fanout" });
    i = end - 1;
  }
  return blocks;
}

import type { Dtos } from "../src/index.ts";

export type WorkflowReview = (id: string) => ((trigger: HTMLButtonElement) => void) | undefined;

export type WorkflowObservation = Readonly<{
  animateMetrics: boolean;
  key: string;
  locator: Dtos["ConversationUsageLocator"];
  read: (request: Dtos["ReadConversationWorkflowRequest"], signal: AbortSignal) => Promise<Dtos["ReadConversationWorkflowResponse"]>;
}>;

type Node = Dtos["ConversationWorkflowNode"];
type Block = { row: Node } | { key: string; lanes: Block[][]; baseDepth: number; join: boolean };

// The host supplies TUI disclosure rows. A lane only exists for 2–4 recorded sibling branches.
export function workflowBlocks(rows: readonly Node[], collapsed: ReadonlySet<string>, width: number): Block[] {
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
    if (width < 100 || visible[i + 1]?.kind !== "Branch" || visible[i + 1]?.depth !== row.depth + 1) continue;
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
    const laneWidth = Math.floor(width / columns.length);
    if (laneWidth < 24) continue;
    blocks.push({key: row.id, lanes: columns.map(column => workflowBlocks(column, collapsed, laneWidth - 1)),
      baseDepth: row.depth + 1, join: row.kind === "Fanout"});
    i = end - 1;
  }
  return blocks;
}

export function workflowShows(blocks: readonly Block[], id: string): boolean {
  return blocks.some(block => "row" in block ? block.row.id === id && !block.row.completed_group
    : block.lanes.some(column => workflowShows(column, id)));
}

// The native workflow renderer reserves a numeric field beside each glyph and drops trailing
// fields when its column budget runs out. The exact values remain in Metrics.
const metricFields = [
  ["↑", 6], ["↓", 5], ["↻", 4], ["+", 4], ["−", 4], ["▧", 3],
] as const;

export function workflowMetrics(summary: Dtos["ConversationWorkflowSummary"]) {
  const usage = summary.heading_usage;
  const values = [usage?.input ?? summary.input, usage?.output ?? summary.output, usage?.cache ?? summary.cache_read,
    summary.insertions, summary.deletions, summary.files ?? 0];
  const measured = values[0]! > 0 || values[1]! > 0 || values[2]! > 0;
  const edits = values[3]! > 0 || values[4]! > 0 || values[5]! > 0;
  const rate = !!usage?.single && values[0]! > 0 && values[2]! > 0;
  const visible = [measured, measured, values[2]! > 0, edits, edits, edits && summary.files != null];
  const fields = metricFields.flatMap(([glyph, width], index) => visible[index] ? [{glyph, width, index}] : []);
  return {values, fields, rate, policy: [usage?.routes, measured, edits, rate, values[2]! > 0].join("/")};
}

export function fitMetrics(fields: ReturnType<typeof workflowMetrics>["fields"], columns: number) {
  let used = 0;
  for (const [index, field] of fields.entries()) {
    used += (index ? 2 : 0) + 1 + field.width;
    if (used > columns) return fields.slice(0, index);
  }
  return fields;
}

export function metricNumber(value: number, width: number, percent: boolean, input: number): string {
  let text = String(value);
  if (percent) text = Math.round(100 * value / Math.max(1, input)) + "%";
  else if (value >= 10_000) {
    const [base, unit] = value >= 1e9 ? [1e9, "G"] as const : value >= 1e6 ? [1e6, "M"] as const : [1e3, "K"] as const;
    const scaled = value / base;
    text = scaled.toFixed(scaled >= 100 ? 0 : scaled >= 10 ? 1 : 2) + unit;
  }
  return text.length <= width ? text : value.toExponential(0).replace("e+", "e");
}

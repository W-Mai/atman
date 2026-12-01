import { expect, test } from "bun:test";
import type { Dtos } from "../src/index.ts";
import { projectReasoning } from "../web/composer-settings.ts";

test("meter hits stay on the active model's scale, including the last of more than eight budgets", () => {
  const budgets = Array.from({ length: 10 }, (_, i) => ({ type: "budget_tokens" as const, tokens: (i + 1) * 512 }));
  const effective = budgets[9]!;
  const snapshot: Dtos["ComposerReasoningState"] = {
    available: true, configured: effective, effective,
    requested: { type: "effort", effort: "high" }, error: "Unsupported effort",
    choices: [{ type: "disabled" }, ...budgets.slice().reverse()],
  };
  const order = budgets.map((_, i) => budgets.length - i);
  for (const source of [snapshot, { ...snapshot, ordered_choices: order }]) {
    const meter = projectReasoning(source)!;
    expect(meter.stops).toEqual(budgets);
    expect(meter.targets.reduce((cells, hit) => cells + hit.cells, 0)).toBe(8);
    expect(meter.targets.at(-1)?.index).toBe(meter.selected);
    expect(meter.filled).toBe(8);
  }
  expect(projectReasoning({ ...snapshot, ordered_choices: [] })?.targets).toEqual([]);
});

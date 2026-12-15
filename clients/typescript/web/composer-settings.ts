import type { Dtos } from "../src/index.ts";

type Reasoning = Dtos["ComposerReasoning"];
type FlowSettings = Dtos["FlowComposerResponse"];
export type ConsoleSettings = Pick<FlowSettings, "model" | "origins" | "catalog" | "trust_choices"> & Readonly<{
  trust?: FlowSettings["trust"];
  edit_revisions?: Partial<Pick<Dtos["ComposerPreferenceRevisions"], "model" | "reasoning" | "trust_mode" | "escalation" | "eager_policy">> | null;
  question?: true;
}>;
const effortRanks = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

export function reasoningLabel(selection: Reasoning): string {
  switch (selection.type) {
    case "provider_default":
      return "Default";
    case "disabled":
      return "Off";
    case "budget_tokens":
      return selection.tokens.toLocaleString() + " tokens";
    case "auto":
      return selection.execution_mode ? "Auto · " + selection.execution_mode : "Auto";
    case "effort":
      return selection.execution_mode ? selection.effort + " · " + selection.execution_mode : selection.effort;
  }
}

export function questionEffort(selection: Reasoning | undefined): string | undefined {
  if (!selection) return undefined;
  switch (selection.type) {
    case "provider_default": return "default";
    case "disabled": return "off";
    case "budget_tokens": return `budget:${selection.tokens}`;
    case "auto": return selection.execution_mode ? `auto@${selection.execution_mode}` : "auto";
    case "effort": return selection.execution_mode ? `${selection.effort}@${selection.execution_mode}` : selection.effort;
  }
}

export function projectReasoning(
  snapshot: Dtos["ComposerReasoningState"],
) {
  if (!snapshot.available) return undefined;
  const current = snapshot.error ? snapshot.effective : snapshot.requested ?? snapshot.effective;
  const requested = snapshot.requested;
  let label = requested ? reasoningLabel(requested) : "Default";
  if (!requested && snapshot.effective && snapshot.effective.type !== "provider_default")
    label += " · " + reasoningLabel(snapshot.effective);
  if (snapshot.error) label += " · " + snapshot.error;

  // Older hosts only send choices. New hosts use the same ordering as the native composer.
  const ordered = snapshot.ordered_choices ?? snapshot.choices.map((choice, index) => {
    const value = current?.type === "budget_tokens"
      ? choice.type === "budget_tokens" ? choice.tokens : -1
      : choice.type === "effort" && (choice.execution_mode ?? null) ===
        (current && "execution_mode" in current ? current.execution_mode ?? null : null)
        ? effortRanks.indexOf(choice.effort) : -1;
    return { index, value };
  }).filter(row => row.value >= 0).sort((a, b) => a.value - b.value).map(row => row.index);
  const stops = ordered.flatMap(index => snapshot.choices[index] ?? []);
  const selected = stops.findIndex(stop => (stop.type === "budget_tokens" && current?.type === "budget_tokens" && stop.tokens === current.tokens) ||
    (stop.type === "effort" && current?.type === "effort" && stop.effort === current.effort && (stop.execution_mode ?? null) === (current.execution_mode ?? null)));
  const fill = (index: number) => index < 0 ? 0 : 8 * (index + 1) / stops.length;
  const targets: { index: number; cells: number }[] = [];
  for (let cell = 0; stops.length && cell < 8; cell++) {
    const index = cell === 7 ? stops.length - 1 : Math.floor(cell * stops.length / 8);
    const previous = targets.at(-1);
    if (previous?.index === index) previous.cells++;
    else targets.push({ index, cells: 1 });
  }
  let marker: string | undefined;
  if (snapshot.error) marker = "!";
  else if (!requested) marker = selected < 0 ? "↳" : undefined;
  else if (requested.type === "disabled" || (requested.type === "effort" && requested.effort === "none")) marker = "⌀";
  else if (requested.type === "auto") marker = "A";
  else if (selected < 0) marker = "◆";
  return { label, marker, stops, targets, selected, filled: fill(selected), fill };

}

export function filterModelRows<Row extends Pick<Dtos["ComposerModelCatalog"]["rows"][number], "key" | "model" | "provider">>(
  rows: readonly Row[],
  query: string,
): Row[] {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (!tokens.length) return [...rows];
  return rows.filter((row) =>
    tokens.every((token) => [row.key, row.model, row.provider].some((field) => field.toLowerCase().includes(token))));
}

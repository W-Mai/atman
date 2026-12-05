import type { Dtos } from "../src/index.ts";

type Row = Dtos["ModelDefinitionRow"];
export type ModelGroup = { provider: string; rows: Row[] };

/** Group label for models that name no provider. */
export const noProvider = "No provider";

/** Rows grouped by provider, groups and rows in the order the host listed them. */
export function groupByProvider(rows: readonly Row[]): ModelGroup[] {
  const groups = new Map<string, Row[]>();
  for (const row of rows) {
    const key = row.options?.provider?.trim() || noProvider;
    const list = groups.get(key);
    if (list) list.push(row); else groups.set(key, [row]);
  }
  return [...groups].map(([provider, list]) => ({ provider, rows: list }));
}

/**
 * Whether a model is the default one. The default is the target of the alias called "smart"
 * (that is what "Use as default" writes); the target may name the definition or its API model.
 * shortcut: the host sends no default flag on a row; replace this when ModelDefinitionRow carries one.
 */
export function isDefaultModel(row: Row, smartTarget: string | undefined): boolean {
  if (!smartTarget) return false;
  const provider = row.options?.provider;
  return smartTarget === row.name || smartTarget === row.model || (!!provider && smartTarget === provider + "/" + row.model);
}

export function smartTarget(aliases: readonly Row[]): string | undefined {
  return aliases.find(row => row.name.toLowerCase() === "smart")?.model || undefined;
}

/** "128k" for a context budget in tokens. */
export function contextLabel(tokens: number | null | undefined): string {
  if (!tokens) return "";
  return tokens >= 1_000_000 ? `${+(tokens / 1_000_000).toFixed(1)}M` : tokens >= 1000 ? `${Math.round(tokens / 1000)}k` : String(tokens);
}

export function reasoningLabel(reasoning: Dtos["ComposerReasoning"] | undefined): string {
  if (!reasoning || reasoning.type === "provider_default") return "";
  if (reasoning.type === "effort") return reasoning.effort;
  if (reasoning.type === "budget_tokens") return `${contextLabel(reasoning.tokens)} think`;
  return reasoning.type;
}

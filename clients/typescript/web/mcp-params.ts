/**
 * A parameter table from the input schema the daemon sends with an MCP tool (`McpCatalogEntry.input_schema`).
 * The daemon already reduced it to the keywords below and masked its text (that is where masking is
 * decided). The page ignores anything of another shape and runs `redact` over the text only as a guard
 * for the simplest shapes (`key=value`, `Bearer`, URL logins), not as a second masker.
 */
import { redact } from "./tool-safe.ts";

export interface ParameterRow {
  readonly name: string;
  readonly type: string;
  readonly required: boolean;
  readonly note: string;
}

const MAX_ROWS = 48;

const object = (value: unknown): Readonly<Record<string, unknown>> | undefined =>
  value !== null && typeof value === "object" && !Array.isArray(value) ? value as Readonly<Record<string, unknown>> : undefined;
const strings = (value: unknown): string[] => Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];

/** `string`, `string|null`, `integer[]`, or the variants of an `anyOf`. Empty when the schema says nothing. */
function typeText(schema: Readonly<Record<string, unknown>>, depth = 0): string {
  const own = typeof schema.type === "string" ? [schema.type] : strings(schema.type);
  if (own.length > 0) {
    const items = object(schema.items);
    return own.map(type => type === "array" && items && depth < 2 && typeText(items, depth + 1) ? `${typeText(items, depth + 1)}[]` : type).join("|");
  }
  for (const key of ["anyOf", "oneOf"] as const) {
    const variants = Array.isArray(schema[key]) ? schema[key].map(variant => object(variant)).filter(variant => variant !== undefined) : [];
    const names = variants.map(variant => typeText(variant, depth + 1)).filter(Boolean);
    if (names.length > 0) return names.join("|");
  }
  return "";
}

function bounds(schema: Readonly<Record<string, unknown>>): string {
  const number = (key: string) => typeof schema[key] === "number" ? String(schema[key]) : "";
  const low = number("minimum") || number("minLength") || number("minItems");
  const high = number("maximum") || number("maxLength") || number("maxItems");
  return low || high ? `${low}..${high}` : "";
}

/** At most 48 rows, in the order the server listed the properties. Empty when there is nothing to table. */
export function parameterRows(schema: unknown): readonly ParameterRow[] {
  const root = object(schema);
  const properties = object(root?.properties);
  if (!root || !properties) return [];
  const required = new Set(strings(root.required));
  return Object.entries(properties).slice(0, MAX_ROWS).map(([name, value]) => {
    const property = object(value) ?? {};
    const allowed = Array.isArray(property.enum)
      ? property.enum.filter(item => ["string", "number", "boolean"].includes(typeof item)).map(String).join(" | ")
      : "";
    const description = typeof property.description === "string" ? property.description : "";
    return {
      name: redact(name),
      type: redact(typeText(property)),
      required: required.has(name),
      note: redact([description, allowed && `one of ${allowed}`, bounds(property)].filter(Boolean).join(" · ")),
    };
  });
}

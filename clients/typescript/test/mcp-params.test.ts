import { expect, test } from "bun:test";
import { parameterRows } from "../web/mcp-params.ts";
import { HIDDEN } from "../web/tool-safe.ts";

test("a schema becomes one row per property with its type, requirement and note", () => {
  const rows = parameterRows({
    type: "object",
    required: ["sql"],
    properties: {
      sql: { type: "string", description: "The statement" },
      mode: { type: ["string", "null"], enum: ["fast", "slow", 3] },
      limit: { type: "integer", minimum: 1, maximum: 50 },
      tags: { type: "array", items: { type: "string" } },
      pick: { anyOf: [{ type: "string" }, { type: "number" }] },
      bare: {},
    },
  });
  expect(rows).toEqual([
    { name: "sql", type: "string", required: true, note: "The statement" },
    { name: "mode", type: "string|null", required: false, note: "one of fast | slow | 3" },
    { name: "limit", type: "integer", required: false, note: "1..50" },
    { name: "tags", type: "string[]", required: false, note: "" },
    { name: "pick", type: "string|number", required: false, note: "" },
    { name: "bare", type: "", required: false, note: "" },
  ]);
});

test("anything that is not a schema with properties gives no rows", () => {
  for (const schema of [undefined, null, "x", [], {}, { properties: [] }, { properties: "x" }]) expect(parameterRows(schema)).toEqual([]);
});

test("a value of the wrong shape is ignored and text is masked again", () => {
  const rows = parameterRows({
    required: "sql",
    properties: { "api_key=abc123": { type: 5, description: "Use API_KEY=abc123 at https://u:p@h.example/x" }, odd: "text" },
  });
  expect(rows).toHaveLength(2);
  expect(rows[0]!.type).toBe("");
  expect(rows[0]!.required).toBe(false);
  expect(JSON.stringify(rows)).not.toContain("u:p@");
  expect(rows[1]).toEqual({ name: "odd", type: "", required: false, note: "" });
  expect(rows[0]!.note).toContain(`API_KEY=${HIDDEN}`);
  expect(rows[0]!.name).toBe(`api_key=${HIDDEN}`);
});

test("at most 48 rows are shown", () => {
  const properties = Object.fromEntries(Array.from({ length: 60 }, (_, i) => [`p${i}`, { type: "string" }]));
  expect(parameterRows({ properties })).toHaveLength(48);
});

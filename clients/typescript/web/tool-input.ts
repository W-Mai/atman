/**
 * What a tool call is about, from the audited fields the daemon sends in `ToolCall.input`
 * (`path`, `cmd`, `url`, `query` and the other listed names, already masked there). Masking is
 * decided in the daemon (`redact_line` in crates/atman-runtime/src/presentation.rs). The page runs
 * `redact` over the text as a guard that only knows `key=value`, `Bearer` and URL logins: it does not
 * cover flags, quoted values or `Header: value`, so it is not a second masker.
 * Order follows `preferred_tool_input_fields` in crates/atman-tui/src/output.rs: the field that says
 * most about the tool comes first.
 */
import { redact } from "./tool-safe.ts";

export interface InputRow {
  readonly label: string;
  readonly value: string;
}

/** Every name the daemon may send, in the order the rest of the rows follow the preferred ones. */
const FIELDS = ["path", "paths", "file", "target", "cmd", "command", "cwd", "url", "query", "pattern", "name", "server", "tool", "handle"] as const;
const MAX_ROWS = 6;

function preferred(tool: string): readonly string[] {
  if (tool.startsWith("fs.") || tool.startsWith("hunk.")) return ["path", "file", "target"];
  if (tool.startsWith("bash.") || tool.startsWith("term.") || tool === "terminal") return ["cmd", "cwd"];
  if (tool.startsWith("flow.") || tool.startsWith("agent.")) return ["handle", "name"];
  if (tool.startsWith("web.") || tool.startsWith("search.")) return ["url", "query"];
  return ["path", "cmd", "query", "url", "handle", "name", "target"];
}

/** The text of one field: a string, or a list of strings joined. Anything else is not shown. */
function fieldText(value: unknown): string {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) return value.filter((item): item is string => typeof item === "string").join(", ");
  return "";
}

/**
 * Rows for the call row, at most six. Unknown names are ignored even if the daemon sends them, and a
 * value that is empty after masking is skipped.
 */
export function inputRows(tool: string, input: unknown): readonly InputRow[] {
  if (input === null || typeof input !== "object" || Array.isArray(input)) return [];
  const object = input as Readonly<Record<string, unknown>>;
  const first = preferred(tool);
  const order = [...first, ...FIELDS.filter(name => !first.includes(name))];
  const rows: InputRow[] = [];
  for (const label of order) {
    if (!(FIELDS as readonly string[]).includes(label) || !Object.hasOwn(object, label)) continue;
    const value = redact(fieldText(object[label]));
    if (value) rows.push({ label, value });
    if (rows.length === MAX_ROWS) break;
  }
  return rows;
}

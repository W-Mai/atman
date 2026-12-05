import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { HttpClient } from "../src/index.ts";
import type { Fetch } from "../src/index.ts";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

function client(methods: Record<string, unknown>): HttpClient {
  const fetch: Fetch = async (_url, init) => {
    const rpc = JSON.parse(String(init?.body)) as { id: string };
    return Response.json({ jsonrpc: "2.0", id: rpc.id, result: {
      protocol_revision: 1, schema_revision: 1, host_generation: "fixture-host", methods,
    } });
  };
  return new HttpClient({ endpoint: "http://127.0.0.1:1/api", token: "t", contract: { protocol_revision: 1, schema_revision: 1 }, fetch });
}

test("the capability catalog keeps the features a method names and drops what is not text", async () => {
  const catalog = await client({
    "flow.conversation": { revision: 1, features: ["tool_input", 7, null, "x"] },
    "flow.events": { revision: 1 },
    "flow.watchers": { revision: 1, features: [] },
  }).capabilities();
  expect(catalog.methods["flow.conversation"]!.features).toEqual(["tool_input", "x"]);
  expect(catalog.methods["flow.events"]).toEqual({ revision: 1 });
  expect(catalog.methods["flow.watchers"]).toEqual({ revision: 1 });
});

test("the operator page asks for the input of a tool call only when the daemon names the feature", () => {
  const workspace = read("workspace.ts");
  expect(workspace).toContain('negotiated.methods["flow.conversation"]?.features?.includes("tool_input")');
  // Both first-page reads and the viewer carry the flag, and each only when it is supported.
  expect(workspace.match(/\.\.\.\(toolInputSupported \? \{ include_tool_input: true \} : \{\}\)/g)).toHaveLength(2);
  expect(workspace).toContain("toolInput: toolInputSupported");
  expect(read("conversation.ts")).toContain("...(options.toolInput ? { include_tool_input: true } : {})");
  // A paired device never asks: the daemon refuses it for every device scope.
  expect(read("device-workspace.ts")).not.toContain("include_tool_input");
  expect(read("device-workspace.ts")).not.toContain("toolInput");
});

test("a closed Session row shows the recorded tail from the directory, masked, and live rows keep their own", () => {
  const workspace = read("workspace.ts");
  expect(workspace).toContain("const tail = tails.get(row.id) ?? row.preview;");
  expect(workspace).toContain('copy.append(element("span", "session-preview", redact(row.tail)));');
  // The live painter must not blank the tail of a row that is not open.
  expect(workspace).toContain('const shown = text || (row.classList.contains("session-open") ? "" : preview?.textContent ?? "");');
  expect(workspace).toContain("[hint?.replace(/ · Enter to .*$/, \"\"), shown]");
});

test("the call row and the MCP browser draw the new rows from the shared helpers", () => {
  expect(read("ConversationPane.svelte")).toContain("{#each inputRows(part.name, part.input) as row}");
  expect(read("ConversationPane.svelte")).toContain('import { inputRows } from "./tool-input.ts";');
  const browser = read("McpBrowser.svelte");
  expect(browser).toContain("parameterRows(item.input_schema)");
  expect(browser).toContain("[read-only]");
  expect(browser).toContain("[destructive]");
  expect(browser).toContain('row.required ? "[x]" : "[ ]"');
});

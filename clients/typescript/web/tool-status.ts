/**
 * Status of a tool call: one glyph, one word and one tone, shared by the call row, the card heading
 * and the problems filter. The failure rule copies `tool_result_failed` in
 * crates/atman-tui/src/app.rs: a tool that returned without an error can still report in its
 * result that its work failed.
 */

export type ToolTone = "ok" | "bad" | "run" | "wait" | "idle";
export type ToolStatus = Readonly<{ glyph: string; word: string; tone: ToolTone }>;

/** The only place that holds the glyphs, so a change of style is one edit. */
export const STATUS = {
  ok: { glyph: "[x]", word: "ok", tone: "ok" },
  failed: { glyph: "✗", word: "failed", tone: "bad" },
  running: { glyph: "◐", word: "running", tone: "run" },
  waiting: { glyph: "Ⅱ", word: "waiting", tone: "wait" },
  pending: { glyph: "[ ]", word: "no result", tone: "idle" },
  call: { glyph: "[ ]", word: "call", tone: "idle" },
} as const satisfies Record<string, ToolStatus>;

type Json = Record<string, unknown>;

function parseObject(content: string | null | undefined): Json | undefined {
  if (!content) return undefined;
  try {
    const value: unknown = JSON.parse(content);
    return value !== null && typeof value === "object" && !Array.isArray(value) ? value as Json : undefined;
  } catch {
    return undefined;
  }
}

const int = (value: unknown): number | undefined => typeof value === "number" && Number.isInteger(value) ? value : undefined;

/**
 * Why a result that came back without `is_error` counts as failed, or `undefined` when it does not.
 * The wording is the status word on the row: short, no sentence.
 */
export function softFailure(tool: string, parsed: Json | undefined): string | undefined {
  if (!parsed) return undefined;
  const status = typeof parsed.status === "string" ? parsed.status : undefined;
  if (tool.startsWith("mcp.")) {
    // Wrapped (`is_error` + `raw`) or raw (`isError` + content) MCP result; `mcp.status` and friends are lists or flags.
    return (parsed.is_error === true && "raw" in parsed) ||
      (parsed.isError === true && ("content" in parsed || "structuredContent" in parsed)) ? "mcp error" : undefined;
  }
  switch (tool) {
    case "bash.spawn":
    case "bash.status": {
      // Only an exited process has `exit_code`; a user kill is not a failure.
      if (status === "timed_out") return "timed out";
      if (status === "failed") return "failed";
      const code = int(parsed.exit_code);
      return code !== undefined && code !== 0 ? `exit ${code}` : undefined;
    }
    case "bash.output":
      return status === "timed_out" ? "timed out" : status === "failed" ? "failed" : undefined;
    case "test.run": {
      if (parsed.timed_out === true) return "timed out";
      const code = int(parsed.exit);
      return code !== undefined && code !== 0 ? `exit ${code}` : undefined;
    }
    case "git.push": return parsed.ok === false ? "push failed" : undefined;
    case "flow.check": return parsed.valid === false ? "invalid" : undefined;
    case "flow.result": {
      const completion = parsed.completion as Json | undefined;
      const result = completion && typeof completion === "object" ? completion.result as Json | undefined : undefined;
      return result && typeof result === "object" && result.kind === "failed" ? "child failed" : undefined;
    }
    case "web.fetch": {
      const code = int(parsed.status);
      return code !== undefined && code >= 400 ? `http ${code}` : undefined;
    }
    // `hunk.apply` with skipped hunks and a cancelled `form.ask` are the caller's choice, not failures.
    default: return undefined;
  }
}

/** `softFailure` on the raw result text; a text that is not a JSON object never fails this way. */
export function toolResultFailed(tool: string, content: string | null | undefined): boolean {
  return softFailure(tool, parseObject(content)) !== undefined;
}

type ResultLike = Readonly<{ failed: boolean; preview?: string | null }>;

/**
 * The failure of a recorded result: the tool's own error first, then the soft rule. The preview is the first
 * 2048 bytes of the result, so a longer JSON result cannot be read here and keeps the tool's own flag.
 */
export function resultFailure(tool: string | undefined, result: ResultLike): string | undefined {
  if (result.failed) return "error";
  return tool ? softFailure(tool, parseObject(result.preview)) : undefined;
}

export function resultStatus(tool: string | undefined, result: ResultLike): ToolStatus {
  const reason = resultFailure(tool, result);
  return reason === undefined ? STATUS.ok : { ...STATUS.failed, word: reason === "error" ? STATUS.failed.word : reason };
}

/** Status of one call row: a recorded result wins, then a waiting approval, then the Work's running state. */
export function callStatus(input: {
  tool: string; result?: ResultLike | undefined; waiting: boolean; running: boolean; linked: boolean;
}): ToolStatus {
  if (input.result) return resultStatus(input.tool, input.result);
  if (input.waiting) return STATUS.waiting;
  if (input.running) return STATUS.running;
  return input.linked ? STATUS.pending : STATUS.call;
}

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
    return partialObject(content);
  }
}

const SPACE = /\s/;
const DEPTH = 32;
const MISSING = Symbol("missing");

/**
 * The keys of a JSON object that was cut off, read as far as the text goes. The daemon keeps the first 2048
 * bytes of a result, so a long result is cut in the middle of a value and `JSON.parse` fails. Only complete
 * values are kept (a string without its closing quote, or a number that touches the end, is dropped), and a
 * cut container keeps what came before the cut. Text that is not an object gives `undefined`; broken syntax
 * gives whatever was read before the break.
 */
export function partialObject(text: string): Json | undefined {
  let at = 0;
  const skip = () => { while (at < text.length && SPACE.test(text[at]!)) at++; };

  function string(): string | typeof MISSING {
    const start = at++;
    while (at < text.length) {
      const ch = text[at]!;
      if (ch === "\\") at += 2;
      else if (ch === '"') {
        at++;
        try { return JSON.parse(text.slice(start, at)) as string; } catch { return MISSING; }
      } else at++;
    }
    return MISSING;
  }

  function value(depth: number): unknown {
    skip();
    const ch = text[at];
    if (ch === "{" || ch === "[") return depth > DEPTH ? MISSING : container(ch, depth);
    if (ch === '"') return string();
    const start = at;
    while (at < text.length && !",}] \t\r\n".includes(text[at]!)) at++;
    if (at >= text.length) return MISSING; // touches the cut: `40` may be `404`
    try { return JSON.parse(text.slice(start, at)) as unknown; } catch { return MISSING; }
  }

  function container(open: string, depth: number): Json | unknown[] {
    const close = open === "{" ? "}" : "]";
    const out: Json = {};
    const list: unknown[] = [];
    at++;
    for (;;) {
      skip();
      if (at >= text.length) break;
      if (text[at] === close) { at++; break; }
      let key: string | typeof MISSING = "";
      if (open === "{") {
        if (text[at] !== '"') break;
        key = string();
        skip();
        if (key === MISSING || text[at] !== ":") break;
        at++;
      }
      const item = value(depth + 1);
      if (item === MISSING) break;
      if (open === "{") out[key as string] = item; else list.push(item);
      skip();
      if (text[at] === ",") at++;
      else if (text[at] !== close) break;
    }
    return open === "{" ? out : list;
  }

  skip();
  if (text[at] !== "{") return undefined;
  const found = container("{", 0) as Json;
  CUT.add(found);
  return found;
}

/** Objects read by `partialObject`: keys after the cut are unknown, so a wrapper key that comes last may be missing. */
const CUT = new WeakSet<object>();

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
    return (parsed.is_error === true && ("raw" in parsed || CUT.has(parsed))) ||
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

/**
 * `tool` and `soft_failed` are set by the daemon, which decides on the whole committed result before the preview
 * is cut. A daemon that predates them sends neither, and a result whose call is on an earlier page has no `tool`.
 */
type ResultLike = Readonly<{ failed: boolean; preview?: string | null; tool?: string | null | undefined; soft_failed?: boolean | undefined }>;

/**
 * The failure of a recorded result: the tool's own error first, then the daemon's verdict, then the scan of the
 * preview. When the daemon named the tool, its `soft_failed` is the answer, including a failure key after the cut
 * of the preview; the reason word is read from the preview when the key is still in it. Without a tool name the
 * preview is scanned: it holds the first 2048 bytes of the result, and a JSON result cut there is read as far as
 * it goes (`partialObject`), so a failure key before the cut counts and one after it is not seen.
 */
export function resultFailure(tool: string | undefined, result: ResultLike): string | undefined {
  if (result.failed) return "error";
  const name = result.tool ?? tool;
  const seen = name ? softFailure(name, parseObject(result.preview)) : undefined;
  if (result.tool == null) return seen;
  if (result.soft_failed !== true) return undefined;
  return seen ?? (name?.startsWith("mcp.") ? "mcp error" : "failed");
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

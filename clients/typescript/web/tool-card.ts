/**
 * Cards for tool results, built in one place from the result text the daemon already sends.
 * A port of the card set in crates/atman-tui/src/history (summary.rs, summary/text.rs, table.rs,
 * table/lists.rs): same headings, glyphs, tones, column priorities and secret hiding.
 * A card is plain data; the component draws it. Nothing here touches the DOM.
 *
 * shortcut: the daemon sends only the first 2048 bytes of a result and no call input, so a longer JSON
 * result falls back to a cleaned text card and input-dependent headings (search query, fetch URL) are
 * left out. Both go away when the daemon sends the full result or the call input (W4).
 */
import { HIDDEN, cleanText, isSecretKey, maskSecrets, redact, safeText, safeUrl, urlSafeText } from "./tool-safe.ts";
import { resultFailure, softFailure } from "./tool-status.ts";

export type Tone = "value" | "meta" | "subtle" | "accent" | "success" | "warn" | "error";
export type Seg = Readonly<{ text: string; tone: Tone; bold?: true }>;
export type Cell = readonly Seg[];
export type Field = Readonly<{ label: string; value: string; tone?: Tone }>;
export type Column = Readonly<{
  label: string;
  /** `fixed`: natural width, at most this many columns. `flex`: takes what is left, never less than `min`. */
  size: { fixed: number } | { flex: number; min: number };
  align: "left" | "right";
  /** 0 keeps the column at every width; a larger number is dropped earlier on a narrow card. */
  drop: number;
}>;
export type TableRow = Readonly<{ cells: readonly Cell[]; details: readonly Field[] }>;
export type DiffLine = Readonly<{ kind: "meta" | "hunk" | "add" | "del" | "ctx"; old?: number; new?: number; text: string }>;

export type Card =
  | Readonly<{
    kind: "summary"; glyph: string; heading: string; subject: string; tone: Tone;
    right: readonly Seg[]; rows: readonly (readonly Seg[])[]; failed: boolean;
  }>
  | Readonly<{
    kind: "table"; heading: string; /** Longest first; the first that fits the width is drawn. */
    headers: readonly { subject?: string; count: string }[];
    columns: readonly Column[]; rows: readonly TableRow[]; facts: readonly Field[]; empty: string; failed: false;
  }>
  | Readonly<{ kind: "diff"; title: string; lines: readonly DiffLine[]; failed: false }>
  | Readonly<{ kind: "text"; lines: readonly string[]; clipped: boolean; failed: boolean }>;

export type ResultInput = Readonly<{ failed: boolean; preview?: string | null; clipped?: boolean; tool?: string | null | undefined; soft_failed?: boolean | undefined }>;

/** Rows of a long body kept, and characters of one line. */
export const BODY_LINES = 200;
const MAX_LINE_CHARS = 1000;
const GENERIC_ROWS = 24;
const OPEN_ROWS = 6;
const BAR_CELLS = 6;
const OPEN_FIELDS = ["error", "message", "reason", "status"];
const ITEM_NAME_FIELDS = ["name", "title", "id", "handle", "path", "file", "query", "url", "message"];

type Json = Record<string, unknown>;
type Row = Seg[];

const seg = (text: string, tone: Tone, bold?: boolean): Seg => bold ? { text, tone, bold: true } : { text, tone };
const meta = (text: string) => seg(text, "meta");
const isObject = (value: unknown): value is Json => value !== null && typeof value === "object" && !Array.isArray(value);
const str = (value: unknown): string | undefined => typeof value === "string" ? value : undefined;
const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;
/**
 * Terminal cells of one character, as the terminal UI counts with display width: East Asian wide and
 * fullwidth characters and emoji take 2, combining marks and zero-width characters 0.
 * shortcut: a range table for the common blocks, not the full Unicode width data; upgrade if a script is wrong.
 */
const WIDE: readonly (readonly [number, number])[] = [
  [0x1100, 0x115f], [0x2e80, 0x303e], [0x3041, 0x33ff], [0x3400, 0x4dbf], [0x4e00, 0xa4cf], [0xa960, 0xa97f],
  [0xac00, 0xd7a3], [0xf900, 0xfaff], [0xfe30, 0xfe6f], [0xff00, 0xff60], [0xffe0, 0xffe6],
  [0x1f300, 0x1f64f], [0x1f900, 0x1f9ff], [0x20000, 0x3fffd],
];
const ZERO = /^[\p{Mn}\p{Me}\p{Cf}]$/u;
function cellsOf(char: string): number {
  const code = char.codePointAt(0)!;
  if (code < 0x300) return 1;
  if (ZERO.test(char)) return 0;
  return WIDE.some(([from, to]) => code >= from && code <= to) ? 2 : 1;
}
/** Display width in cells. */
export const chars = (text: string) => { let sum = 0; for (const char of text) sum += cellsOf(char); return sum; };
/** The longest start of `text` that fits in `count` cells. */
export function take(text: string, count: number): string {
  let used = 0, out = "";
  for (const char of text) {
    const width = cellsOf(char);
    if (used + width > count) break;
    used += width; out += char;
  }
  return out;
}
const pad = (text: string, width: number) => text + " ".repeat(Math.max(0, width - chars(text)));
const squash = (text: string) => oneLine(text).split(/\s+/).filter(Boolean).join(" ");
const oneLine = (text: string) => cleanText(text).replace(/[\n\t]/g, " ");

function sizeLabel(bytes: number): string {
  return bytes < 1024 ? `${bytes} B` : bytes < 1048576 ? `${Math.ceil(bytes / 1024)} KB` : `${(bytes / 1048576).toFixed(1)} MB`;
}

/** A value on one line: a string cut at 200 characters, a list or object counted. */
function valueLabel(value: unknown): string {
  if (typeof value === "string") {
    const text = urlSafeText(cleanText(value).replace(/\n/g, " "));
    return chars(text) > 200 ? `${take(text, 200)}…` : text;
  }
  if (Array.isArray(value)) return `[${plural(value.length, "item", "items")}]`;
  if (isObject(value)) return `{${plural(Object.keys(value).length, "field", "fields")}}`;
  return String(value);
}

/** A list of at most five plain values is written out; anything nested shows only its size. */
function inlineLabel(value: unknown): string {
  if (!Array.isArray(value) || value.length === 0 || !value.every(item => item === null || typeof item !== "object")) return valueLabel(value);
  const shown = value.slice(0, 5).map(valueLabel).join(", ");
  return value.length > 5 ? `${shown}, … +${value.length - 5}` : shown;
}

function itemLabel(item: unknown): string {
  if (!isObject(item)) return inlineLabel(item);
  const plainValue = (value: unknown) => value !== null && typeof value !== "object";
  for (const key of ITEM_NAME_FIELDS) if (plainValue(item[key])) return valueLabel(item[key]);
  const first = Object.entries(item).find(([key, value]) => plainValue(value) && !isSecretKey(key));
  return first ? `${cleanText(first[0])}: ${valueLabel(first[1])}` : valueLabel(item);
}

function summary(glyph: string, heading: string, subject: string, tone: Tone, right: Seg[], rows: Row[]): Card {
  return { kind: "summary", glyph, heading, subject, tone, right, rows, failed: tone === "error" };
}

// ---------- text helpers ----------

const lineText = (line: string) => take(cleanText(line.trimEnd()).replace(/\t/g, "  "), MAX_LINE_CHARS);

function moreRow(total: number, kept: number): Row[] {
  const left = total - kept;
  return left > 0 ? [[meta(`… ${left} more ${left === 1 ? "line" : "lines"}`)]] : [];
}

/** Markdown as rows of tones: headings in the accent colour, quotes dim, notices as warnings. */
function markdownRows(text: string): Row[] {
  const rows: Row[] = [];
  let fenced = false;
  let blank = false;
  for (const raw of text.split("\n")) {
    if (rows.length >= BODY_LINES) break;
    const line = lineText(raw);
    if (/^\s*(```|~~~)/.test(line)) { fenced = !fenced; continue; }
    if (!fenced && line.trim() === "") { blank = rows.length > 0; continue; }
    if (blank) { rows.push([seg("", "meta")]); blank = false; }
    if (fenced) rows.push([meta("│ "), seg(line, "value")]);
    else if (/^#{1,6}\s/.test(line)) rows.push([seg(line.replace(/^#{1,6}\s+/, ""), "accent", true)]);
    else if (/^>\s?/.test(line)) rows.push([meta(line.replace(/^>\s?/, ""))]);
    else if (/^\s*[-*+]\s/.test(line)) rows.push([meta("•  "), seg(line.replace(/^\s*[-*+]\s+/, ""), "value")]);
    else if (line.startsWith("[atman: ")) rows.push([seg(line, "warn")]);
    else rows.push([seg(line, "value")]);
  }
  return rows;
}

// ---------- summary cards ----------

function planCard(content: string): Card | undefined {
  let title = "", id = "";
  const notices: string[] = [];
  const steps: [boolean, string][] = [];
  for (const line of content.split("\n")) {
    if (line.startsWith("# Plan:")) title = lineText(line.slice(7)).trim();
    else if (line.startsWith("_id: ")) id = lineText(line.slice(5).split(" · ")[0]!).replace(/_+$/, "");
    else if (line.startsWith("[Output truncated") || line.startsWith("[atman: ")) notices.push(lineText(line));
    else if (line.startsWith("- [x] ")) steps.push([true, lineText(line.slice(6))]);
    else if (line.startsWith("- [ ] ")) steps.push([false, lineText(line.slice(6))]);
  }
  if (!title && steps.length === 0)
    return content.trim() === "" ? summary("◇", "no plan", "", "accent", [], [[meta("(no plan written yet)")]]) : undefined;
  const total = steps.length, done = steps.filter(([ok]) => ok).length, complete = total > 0 && done === total;
  const filled = complete ? BAR_CELLS : done === 0 || total === 0 ? 0 : Math.min(BAR_CELLS - 1, Math.max(1, Math.floor(done * BAR_CELLS / total)));
  const rows: Row[] = [];
  if (id) rows.push([meta("id  "), seg(id, "value")]);
  if (steps.length === 0 && notices.length === 0) rows.push([meta("(no steps)")]);
  for (const [ok, text] of steps.slice(0, BODY_LINES)) rows.push([seg(ok ? "[x] " : "[ ] ", "accent"), seg(text, ok ? "meta" : "value")]);
  rows.push(...moreRow(total, BODY_LINES), ...notices.map((notice): Row => [seg(notice, "warn")]));
  return summary(complete ? "✓" : "◇", "plan", title, complete ? "success" : "accent",
    [seg("▰".repeat(filled), complete ? "success" : "accent"), meta("▱".repeat(BAR_CELLS - filled)), meta(` ${done}/${total}`)], rows);
}

function gitPushCard(parsed: Json): Card | undefined {
  if (typeof parsed.ok !== "boolean") return undefined;
  const ok = parsed.ok;
  const text = (key: string) => cleanText(str(parsed[key]) ?? "");
  const remote = text("remote"), branch = text("branch");
  const subject = remote && branch ? `${remote}/${branch}` : remote || branch;
  const rows: Row[] = text("output").split("\n").map(line => line.trimEnd()).filter(Boolean).slice(0, BODY_LINES).map(line => {
    const head = line.trimStart();
    const tone: Tone = ok ? "meta" : /^(error:|fatal:)/.test(head) || head.includes("[rejected]") ? "error" : /^(hint:|remote:)/.test(head) ? "meta" : "value";
    return [seg(safeText(line), tone)];
  });
  if (rows.length === 0) rows.push([meta("(no output)")]);
  const right = parsed.force_with_lease === true ? [seg("force-with-lease", "warn")] : [];
  return ok ? summary("✓", "pushed", subject, "success", right, rows) : summary("✗", "push failed", subject, "error", right, rows);
}

function flowCheckCard(parsed: Json): Card | undefined {
  if (typeof parsed.valid !== "boolean") return undefined;
  const list = (key: string): unknown[] => Array.isArray(parsed[key]) ? parsed[key] as unknown[] : [];
  const errors = list("errors"), warnings = list("warnings");
  const rows: Row[] = [];
  for (const [items, mark, tone] of [[errors, "✗  ", "error"], [warnings, "⚠  ", "warn"]] as const)
    for (const item of items.slice(0, BODY_LINES / 2)) {
      const field = (key: string) => cleanText(isObject(item) ? str(item[key]) ?? "" : "");
      rows.push([seg(mark, tone), seg(field("message").replace(/\n/g, " "), tone)]);
      const place = [field("kind"), field("flow")].filter(Boolean).join(" · ");
      if (place) rows.push([meta(`   ${place}`)]);
    }
  if (rows.length === 0) rows.push([meta("no errors or warnings")]);
  const count = (n: number, one: string, many: string, tone: Tone) => seg(plural(n, one, many), n === 0 ? "meta" : tone);
  const right = [count(errors.length, "error", "errors", "error"), meta(" · "), count(warnings.length, "warning", "warnings", "warn")];
  return parsed.valid ? summary("✓", "flow valid", "", "success", right, rows) : summary("✗", "flow invalid", "", "error", right, rows);
}

function webFetchCard(parsed: Json): Card | undefined {
  const status = typeof parsed.status === "number" ? parsed.status : undefined;
  if (status === undefined) return undefined;
  const body = cleanText(str(parsed.body) ?? "");
  const kind = (str(parsed.content_type) ?? "").toLowerCase();
  const clipped = parsed.truncated === true;
  if (status >= 400) {
    const right: Seg[] = [];
    if (str(parsed.content_type)) right.push(meta(cleanText(str(parsed.content_type)!)));
    if (clipped) right.push(meta(" · truncated"));
    let rows: Row[] = body.split("\n").map(line => line.trimEnd()).slice(0, BODY_LINES).map(line => [seg(safeText(line), "value")]);
    if (rows.every(row => row[0]!.text === "")) rows = [[meta("(empty body)")]];
    return summary("✗", `fetch ${status}`, "", "error", right, rows);
  }
  if (!["html", "markdown"].some(word => kind.includes(word)) || str(parsed.body) === undefined) return undefined;
  const right = [meta(`${cleanText(kind.split(";")[0]!)} · ${sizeLabel(new TextEncoder().encode(body).length)}`)];
  if (clipped) right.push(seg(" · truncated", "warn"));
  const rows = markdownRows(body);
  return summary("◇", `fetch ${status}`, "", "accent", right, rows.length ? rows : [[meta("(empty body)")]]);
}

function hunkApplyCard(parsed: Json): Card | undefined {
  if (!Array.isArray(parsed.applied_hunks)) return undefined;
  const ids = (value: unknown) => Array.isArray(value) ? value.map(String) : [];
  const applied = ids(parsed.applied_hunks), skipped = ids(parsed.skipped_hunks);
  const total = typeof parsed.total_hunks === "number" ? parsed.total_hunks : applied.length + skipped.length;
  const path = cleanText(str(parsed.path) ?? "");
  const list = (items: string[]) => items.slice(0, 12).join(", ") + (items.length > 12 ? `, … +${items.length - 12}` : "");
  const rows: Row[] = [];
  if (applied.length) rows.push([meta("applied  "), seg(list(applied), "success")]);
  if (skipped.length) rows.push([meta("skipped  "), seg(list(skipped), "warn")]);
  const right = [meta(`${applied.length} of ${plural(total, "hunk", "hunks")}`)];
  if (applied.length === 0) return summary("⚠", "nothing applied", path, "warn", right, rows);
  return summary(skipped.length === 0 ? "✓" : "⚠", "applied", path, skipped.length === 0 ? "success" : "warn", right, rows);
}

const duration = (ms: number) => ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;

/** Counts from the one `test result:` line libtest prints; a workspace run prints several and gives no counts. */
function cargoCounts(stdout: string): [number, number, number | undefined] | undefined {
  const lines = stdout.split("\n").map(line => line.trimStart()).filter(line => line.startsWith("test result: "));
  if (lines.length !== 1) return undefined;
  const count = (label: string) => {
    const hit = new RegExp(`(\\d+) ${label}\\b`).exec(lines[0]!);
    return hit ? Number(hit[1]) : undefined;
  };
  const passed = count("passed"), failed = count("failed");
  return passed === undefined || failed === undefined ? undefined : [passed, failed, count("ignored")];
}

function testRunCard(parsed: Json): Card | undefined {
  const exit = typeof parsed.exit === "number" ? parsed.exit : undefined;
  if (exit === undefined) return undefined;
  const timedOut = parsed.timed_out === true, failed = exit !== 0 || timedOut;
  const right = [timedOut ? seg("timed out", "error", true) : failed ? seg(`exit ${exit}`, "error", true) : meta(`exit ${exit}`)];
  if (typeof parsed.duration_ms === "number") right.push(meta(` · ${duration(parsed.duration_ms)}`));
  const rows: Row[] = [];
  const framework = cleanText(str(parsed.framework) ?? "");
  if (framework === "cargo") {
    const stdout = str(parsed.stdout_tail) ?? "";
    const counts = cargoCounts(stdout);
    if (counts) rows.push([seg(`${counts[0]} passed`, "success"), meta("  ·  "),
      counts[1] > 0 ? seg(`${counts[1]} failed`, "error", true) : meta("0 failed"), ...(counts[2] === undefined ? [] : [meta("  ·  "), meta(`${counts[2]} ignored`)])]);
    const names = [...new Set(stdout.split("\n").flatMap(line => {
      const hit = /^test (.*) \.\.\. FAILED$/.exec(line.trim());
      return hit ? [cleanText(hit[1]!)] : [];
    }))];
    for (const name of names.slice(0, 8)) rows.push([seg("✗  ", "error"), seg(name, "error")]);
    if (names.length > 8) rows.push([meta(`   … ${names.length - 8} more`)]);
  }
  const command = redact(str(parsed.cmd) ?? "");
  if (command) rows.push([meta("$  "), seg(command, "value")]);
  return summary(failed ? "✗" : "✓", timedOut ? "tests timed out" : failed ? "tests failed" : "tests passed", framework, failed ? "error" : "success", right, rows);
}

/** The chunk of a background process: `[err]` lines get the error tone and the frames are removed. */
function frameRows(text: string): Row[] {
  const lines = text.split("\n");
  return [...lines.slice(0, BODY_LINES).map((line): Row => {
    const err = line.startsWith("[err] ");
    return [seg(safeText(lineText(err || line.startsWith("[out] ") ? line.slice(6) : line)), err ? "error" : "value")];
  }), ...moreRow(lines.length, BODY_LINES)];
}

function bashOutputCard(parsed: Json): Card | undefined {
  const chunk = str(parsed.chunk);
  if (chunk === undefined) return undefined;
  const rows = chunk === "" ? [] : frameRows(chunk);
  if (parsed.truncated === true) rows.unshift([seg("⚠  earlier output was dropped from the buffer", "warn")]);
  if (rows.length === 0) rows.push([meta("(no new output)")]);
  const status = cleanText(str(parsed.status) ?? "");
  const right: Seg[] = status ? [seg(status, status === "running" ? "accent" : status === "failed" || status === "timed_out" ? "error" : "meta")] : [];
  if (typeof parsed.cursor === "number" && typeof parsed.next_cursor === "number") right.push(meta(` · bytes ${parsed.cursor}–${parsed.next_cursor}`));
  if (parsed.eof === true) right.push(meta(" · end")); else if (parsed.eof === false) right.push(seg(" · more", "warn"));
  // The same rule as the row: a failed or timed-out command reddens the whole card, not only its status word.
  const bad = status === "failed" || status === "timed_out";
  return summary(bad ? "✗" : "◇", "output", cleanText(str(parsed.handle) ?? ""), bad ? "error" : "accent", right, rows);
}

/** `bash.spawn` and `bash.status`: the end of a command with its output. */
function bashCard(parsed: Json): Card | undefined {
  if (!("handle" in parsed || "exit_code" in parsed || "status" in parsed)) return undefined;
  const status = str(parsed.status) ?? "";
  const code = typeof parsed.exit_code === "number" ? parsed.exit_code : undefined;
  const [glyph, heading, tone]: [string, string, Tone] =
    status === "timed_out" ? ["✗", "timed out", "error"] : status === "failed" ? ["✗", "failed", "error"]
    : code !== undefined && code !== 0 ? ["✗", `exit ${code}`, "error"] : code === 0 ? ["✓", "exit 0", "success"]
    : status === "running" ? ["◐", "running", "accent"] : status === "killed" ? ["⊘", "killed", "meta"] : ["◇", cleanText(status) || "bash", "accent"];
  const output = str(parsed.output);
  const rows = output ? frameRows(output) : [[meta(parsed.log_path ? "(output is in the process log)" : "(no output)")]];
  return summary(glyph, heading, cleanText(str(parsed.handle) ?? ""), tone, [], rows);
}

function flowResultCard(parsed: Json): Card | undefined {
  if (!("completion" in parsed)) return undefined;
  const completion = parsed.completion;
  if (completion === null) return summary("◐", "no result yet", "", "accent", [], [[meta("(the turn has not finished)")]]);
  if (!isObject(completion) || !isObject(completion.result)) return undefined;
  const result = completion.result;
  const outcome = typeof completion.outcome === "string" ? cleanText(completion.outcome) : "";
  const finished = (str(completion.finished_at) ?? "").split("T")[1];
  const right = finished ? [meta(cleanText(take(finished, 8)))] : [];
  const value = result.value;
  if (result.kind === "returned") {
    const stored = isObject(value) ? value : undefined;
    const rows = stored?.type === "string" ? markdownRows(str(stored.value) ?? "") : value === undefined ? [] : [[seg(valueLabel(stored?.value ?? value), "value")]];
    return summary("✓", "result", outcome, "success", right, rows.length ? rows : [[meta("(empty)")]]);
  }
  if (result.kind === "failed") {
    const message = typeof value === "string" ? cleanText(value) : isObject(value) && Object.keys(value).length === 1 ? valueLabel(Object.values(value)[0]) : value === undefined ? "" : valueLabel(value);
    return summary("✗", "failed", outcome, "error", right, [[seg(safeText(message), "error")]]);
  }
  return summary("⚠", "no returned value", outcome, "warn", right, [[meta("(empty)")]]);
}

function answerCard(parsed: Json): Card | undefined {
  const text = str(parsed.chunk) ?? str(parsed.output);
  if (text === undefined || typeof parsed.handle !== "string") return undefined;
  const rows = markdownRows(text);
  const right = parsed.chunk !== undefined && parsed.eof === false ? [seg("more", "warn")] : [meta(sizeLabel(new TextEncoder().encode(text).length))];
  return summary("◇", "answer", cleanText(parsed.handle).slice(-8), "accent", right, rows.length ? rows : [[meta("(no output yet)")]]);
}

function mcpText(parsed: Json): string {
  if (str(parsed.text)) return str(parsed.text)!;
  const root = isObject(parsed.raw) ? parsed.raw : parsed;
  return Array.isArray(root.content)
    ? root.content.flatMap(block => isObject(block) && block.type === "text" && typeof block.text === "string" ? [block.text] : []).join("\n") : "";
}

function mcpCard(tool: string, parsed: Json): Card | undefined {
  const root = isObject(parsed.raw) ? parsed.raw : parsed;
  const blocks = Array.isArray(root.content) ? root.content : undefined;
  const structured = root.structuredContent;
  if (!blocks && structured === undefined) return undefined;
  const rows: Row[] = [];
  for (const block of blocks ?? []) {
    const kind = isObject(block) ? str(block.type) ?? "" : "";
    const field = (key: string) => isObject(block) ? str(block[key]) : undefined;
    if (kind === "text") for (const line of cleanText(field("text") ?? "").split("\n")) rows.push([seg(safeText(line), "value")]);
    else if (kind === "image" || kind === "audio") {
      const data = field("data");
      const size = data ? sizeLabel(Math.max(0, Math.floor(data.length / 4) * 3 - (/=+$/.exec(data)?.[0].length ?? 0))) : undefined;
      rows.push([meta("▣  "), meta(size ? `${cleanText(field("mimeType") ?? kind)} · ${size}` : cleanText(field("mimeType") ?? kind))]);
    } else if (kind === "resource") rows.push([meta("▤  "), meta(`resource · ${safeUrl(isObject(block) && isObject(block.resource) ? str(block.resource.uri) ?? "" : "")}`)]);
    else if (kind === "resource_link") rows.push([meta("▤  "), meta(`link · ${safeUrl(field("name") ?? field("uri") ?? "")}`)]);
    else rows.push([meta(`?  ${cleanText(kind)}`)]);
  }
  if (isObject(structured)) {
    rows.push([meta("▤  "), meta(`structured · ${plural(Object.keys(structured).length, "field", "fields")}`)]);
    const entries = Object.entries(structured);
    const width = Math.min(16, Math.max(0, ...entries.map(([key]) => chars(key))));
    for (const [key, value] of entries) rows.push([meta(`   ${pad(take(cleanText(key), width), width)}  `), seg(isSecretKey(key) ? HIDDEN : valueLabel(value), "value")]);
  } else if (structured !== undefined) rows.push([meta("▤  "), meta(`structured · ${valueLabel(structured)}`)]);
  return summary("◇", "result", "", "accent", [meta(tool)], rows);
}

/** A key/value card for any result no other card claims. Credential fields are shown as hidden. */
function genericCard(tool: string, parsed: unknown): Card | undefined {
  if (parsed === null || parsed === undefined) return undefined;
  const rows: Row[] = [];
  if (isObject(parsed)) {
    const entries = Object.entries(parsed);
    const labels = entries.map(([key]) => cleanText(key).replace(/\n/g, " "));
    const width = Math.min(16, Math.max(0, ...labels.map(chars)));
    entries.slice(0, GENERIC_ROWS).forEach(([key, value], at) => {
      const row: Row = [meta(`${pad(take(labels[at]!, width), width)}  `)];
      if (isSecretKey(key)) row.push(seg(HIDDEN, "value"), meta("  hidden"));
      else row.push(seg(inlineLabel(value), "value"));
      rows.push(row);
      if (isObject(value) && OPEN_FIELDS.includes(key)) {
        const inner = Object.entries(value);
        for (const [name, innerValue] of inner.slice(0, OPEN_ROWS))
          rows.push([meta(`   ${cleanText(name).replace(/\n/g, " ")}  `), seg(isSecretKey(name) ? HIDDEN : inlineLabel(innerValue), "value")]);
        if (inner.length > OPEN_ROWS) rows.push([meta(`   … ${plural(inner.length - OPEN_ROWS, "field", "fields")} more`)]);
      }
    });
    if (entries.length > GENERIC_ROWS) rows.push([meta(`… ${plural(entries.length - GENERIC_ROWS, "field", "fields")} more`)]);
  } else if (Array.isArray(parsed)) {
    rows.push([meta(plural(parsed.length, "item", "items"))]);
    for (const item of parsed.slice(0, GENERIC_ROWS)) rows.push([meta("·  "), seg(itemLabel(item), "value")]);
    if (parsed.length > GENERIC_ROWS) rows.push([meta(`   … ${parsed.length - GENERIC_ROWS} more`)]);
  } else rows.push([seg(valueLabel(parsed), "value")]);
  return summary("◇", "result", "", "accent", [meta(cleanText(tool))], rows);
}

// ---------- diff ----------

const DIFF_PREVIEW_ROWS = 15;

/** Unified diff text as numbered rows. */
export function parseDiff(diff: string): DiffLine[] {
  const out: DiffLine[] = [];
  let before = 0, after = 0;
  for (const source of cleanText(diff).split("\n")) {
    if (source === "" && out.length && out.at(-1)!.kind === "meta") continue;
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(source);
    if (hunk) { before = Number(hunk[1]); after = Number(hunk[2]); out.push({ kind: "hunk", text: source }); }
    else if (/^(\+\+\+|---|diff --git|index )/.test(source)) out.push({ kind: "meta", text: source });
    else if (source.startsWith("+")) out.push({ kind: "add", new: after++, text: source.slice(1) });
    else if (source.startsWith("-")) out.push({ kind: "del", old: before++, text: source.slice(1) });
    else if (source.startsWith("\\")) out.push({ kind: "meta", text: source });
    else out.push({ kind: "ctx", old: before++, new: after++, text: source.startsWith(" ") ? source.slice(1) : source });
  }
  while (out.at(-1)?.kind === "ctx" && out.at(-1)!.text === "") out.pop();
  return out;
}

/**
 * Rows of a long diff to show while it is collapsed: groups of changes (more than three rows apart start
 * a new group), each centred in an equal share of the budget.
 */
export function diffPreviewRows(lines: readonly DiffLine[], max = DIFF_PREVIEW_ROWS): number[] {
  const total = lines.length;
  if (total <= max) return lines.map((_, at) => at);
  const changes = lines.flatMap((line, at) => line.kind === "ctx" ? [] : [at]);
  if (changes.length === 0) return Array.from({ length: max }, (_, at) => at);
  const groups: number[][] = [[changes[0]!]];
  for (const at of changes.slice(1)) {
    if (at - groups.at(-1)!.at(-1)! > 3) groups.push([at]); else groups.at(-1)!.push(at);
  }
  const share = Math.max(1, Math.floor(max / groups.length));
  const chosen = new Set<number>();
  for (const group of groups) {
    const centre = group[Math.floor(group.length / 2)]!;
    const start = Math.max(0, Math.min(total - share, centre - Math.floor(share / 2)));
    for (let at = start; at < Math.min(total, start + share); at++) chosen.add(at);
  }
  return [...chosen].sort((a, b) => a - b).slice(0, max);
}

const DIFF_TOOLS = /^(fs\.edit|fs\.write|anchor\.(edit|write|undo)|hunk\.|git\.(diff|show)$)/;

function diffCard(tool: string, parsed: Json): Card | undefined {
  const diff = str(parsed.diff);
  if (!diff || !DIFF_TOOLS.test(tool)) return undefined;
  const title = tool === "git.diff" ? "git diff" : tool === "git.show" ? `git show ${cleanText(str(parsed.sha) ?? "")}`.trim() : cleanText(str(parsed.path) ?? tool);
  // A card for one file names it in the title; the --- and +++ lines would say it again, so the terminal's diff card leaves them out.
  const oneFile = !tool.startsWith("git.");
  const lines = parseDiff(diff).filter(line => !(oneFile && line.kind === "meta" && /^(---|\+\+\+)/.test(line.text)));
  return { kind: "diff", title, lines, failed: false };
}

// ---------- tables ----------

const col = (label: string, size: Column["size"], align: Column["align"], drop: number): Column => ({ label, size, align, drop });
const fixed = (label: string, width: number, align: Column["align"] = "left", drop = 0) => col(label, { fixed: width }, align, drop);
const flex = (label: string, weight: number, min: number, drop = 0) => col(label, { flex: weight, min }, "left", drop);
const cell = (text: string, tone: Tone): Cell => { const line = oneLine(text); return line ? [seg(line, tone)] : []; };
const dash: Cell = [meta("—")];
const header = (long: string, short = long) => [{ count: long }, ...(short !== long ? [{ count: short }] : []), { count: long.match(/^\d+/)?.[0] ?? "" }];

function table(heading: string, headers: Extract<Card, { kind: "table" }>["headers"],
  columns: Column[], rows: TableRow[], empty: string, facts: Field[] = []): Card {
  return { kind: "table", heading, headers, columns, rows, facts, empty, failed: false };
}

function gitStatusTable(parsed: Json): Card | undefined {
  const lists = ["staged", "unstaged", "untracked"].map(key => parsed[key]);
  if (!lists.every(Array.isArray)) return undefined;
  const [staged, unstaged, untracked] = lists as unknown[][];
  const rows: TableRow[] = [];
  const change = (area: string, areaTone: Tone, path: string, kind: string): TableRow => ({
    cells: [cell(area, areaTone), cell(kind, ({ modified: "value", new: "success", deleted: "error", renamed: "accent" } as Record<string, Tone>)[kind] ?? "meta"), cell(path, "value")],
    details: [{ label: "path", value: oneLine(path) }],
  });
  for (const [area, tone, entries] of [["staged", "success", staged!], ["unstaged", "warn", unstaged!]] as const)
    for (const entry of entries) {
      if (!isObject(entry) || !str(entry.path) || !str(entry.status)) return undefined;
      rows.push(change(area, tone, str(entry.path)!, str(entry.status)!));
    }
  for (const path of untracked!) { if (typeof path !== "string") return undefined; rows.push(change("new", "meta", path, "new")); }
  const changes = plural(rows.length, "change", "changes");
  return table("status", rows.length === 0 ? [{ count: "clean" }] : [{ count: `${changes} · ${staged!.length} staged · ${unstaged!.length} unstaged · ${untracked!.length} new` }, { count: changes }, { count: String(rows.length) }],
    [fixed("area", 8), fixed("change", 8, "left", 2), flex("path", 1, 16)], rows, "clean — nothing to commit");
}

function gitBranchTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  let current: string | undefined;
  const rows: TableRow[] = [];
  for (const branch of parsed) {
    if (!isObject(branch) || !str(branch.name) || typeof branch.current !== "boolean") return undefined;
    const name = str(branch.name)!, sha = str(branch.sha), upstream = str(branch.upstream);
    if (branch.current) current = oneLine(name);
    rows.push({
      cells: [branch.current ? [seg("●", "accent")] : [], [seg(oneLine(name), "value", branch.current)], sha ? cell(take(sha, 7), "meta") : dash, upstream ? cell(upstream, "meta") : dash],
      details: [...(sha ? [{ label: "sha", value: oneLine(sha) }] : []), { label: "track", value: upstream ? oneLine(upstream) : "no upstream" }],
    });
  }
  const local = `${rows.length} local`;
  return table("branches", [{ ...(current ? { subject: `on ${current}` } : {}), count: local }, { count: String(rows.length) }],
    [fixed("", 1), flex("branch", 2, 10), fixed("sha", 7, "left", 1), { ...flex("upstream", 1, 12), drop: 2 }], rows, "(no local branches)");
}

function gitTagTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed) || !parsed.every(tag => typeof tag === "string")) return undefined;
  const count = plural(parsed.length, "tag", "tags");
  return table("tags", header(count), [flex("tag", 1, 8)], parsed.map(tag => ({ cells: [cell(tag as string, "value")], details: [] })), "(no tags)");
}

function gitRemoteTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  const rows: TableRow[] = [];
  for (const remote of parsed) {
    if (!isObject(remote) || !str(remote.name)) return undefined;
    const fetch = str(remote.url) ? safeUrl(str(remote.url)!) : undefined;
    const push = str(remote.push_url) ? safeUrl(str(remote.push_url)!) : undefined;
    rows.push({
      cells: [cell(str(remote.name)!, "value"), fetch ? cell(fetch, "meta") : dash],
      details: [...(fetch ? [{ label: "fetch", value: fetch }] : []), ...(push && push !== fetch ? [{ label: "push", value: push }] : [])],
    });
  }
  const count = plural(rows.length, "remote", "remotes");
  return table("remotes", header(count), [fixed("remote", 12), flex("url", 1, 16)], rows, "(no remotes)");
}

function gitLogTable(parsed: Json): Card | undefined {
  if (!Array.isArray(parsed.commits)) return undefined;
  const rows: TableRow[] = [];
  for (const commit of parsed.commits) {
    if (!isObject(commit) || !str(commit.sha)) return undefined;
    const author = str(commit.author) ?? "";
    const stats = isObject(commit.stats) ? commit.stats : {};
    const num = (key: string) => typeof stats[key] === "number" ? stats[key] as number : 0;
    const added = num("insertions"), removed = num("deletions");
    const seconds = Number(str(commit.date));
    const when = Number.isFinite(seconds) && str(commit.date) ? new Date(seconds * 1000) : undefined;
    const pad = (n: number) => String(n).padStart(2, "0");
    rows.push({
      cells: [cell(take(str(commit.sha)!, 7), "accent"), cell(str(commit.message) ?? "", "value"), cell(author.split(" <")[0]!, "meta"),
        when ? cell(`${pad(when.getMonth() + 1)}-${pad(when.getDate())} ${pad(when.getHours())}:${pad(when.getMinutes())}`, "meta") : dash,
        added > 0 || removed > 0 ? [seg(`+${added}`, "success"), meta(" "), seg(`−${removed}`, "error")] : dash],
      details: [{ label: "sha", value: oneLine(str(commit.sha)!) }, { label: "author", value: oneLine(author) }, { label: "files", value: String(num("files")) }],
    });
  }
  const count = plural(rows.length, "commit", "commits");
  return table("commits", [{ count }, { count: String(rows.length) }],
    [fixed("sha", 7), flex("message", 1, 16), fixed("author", 12, "left", 3), fixed("date", 11, "right", 1), fixed("change", 10, "right", 2)], rows, "(no commits)");
}

function hostOf(url: string): string {
  const rest = safeUrl(url).split("://").slice(-1)[0]!;
  return rest.split(/[/?#]/)[0]!.replace(/^www\./, "");
}

function webSearchTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  const rows: TableRow[] = [];
  for (const [at, hit] of parsed.entries()) {
    if (!isObject(hit) || !str(hit.title) || !str(hit.url)) return undefined;
    const snippet = squash(str(hit.snippet) ?? "");
    const details: Field[] = [{ label: "url", value: safeUrl(str(hit.url)!) }];
    if (str(hit.published_date)) details.push({ label: "date", value: oneLine(str(hit.published_date)!) });
    if (typeof hit.score === "number") details.push({ label: "score", value: hit.score.toFixed(2) });
    if (snippet) details.push({ label: "about", value: snippet });
    rows.push({ cells: [cell(String(at + 1), "subtle"), cell(str(hit.title)!, "value"), cell(hostOf(str(hit.url)!), "accent"), cell(snippet, "meta")], details });
  }
  const count = plural(rows.length, "result", "results");
  return table("web search", header(count), [fixed("#", 2, "right", 3), flex("title", 2, 14), fixed("site", 16, "left", 1), { ...flex("snippet", 3, 16), drop: 2 }], rows, "(no results)");
}

/**
 * `image.generate`, `audio.generate`, `video.generate`: the saved files, or the video job that was started.
 * A port of `media` in crates/atman-tui/src/history/table/lists.rs.
 * shortcut: a cell is cut at its end here, so the file name is the cell and the folder is a detail line.
 */
function mediaTable(parsed: unknown): Card | undefined {
  if (!isObject(parsed) || !str(parsed.kind)) return undefined;
  const kind = str(parsed.kind)!;
  const model = str(parsed.model);
  const rows: TableRow[] = [];
  const running = !Array.isArray(parsed.files);
  if (Array.isArray(parsed.files)) {
    for (const file of parsed.files) {
      if (!isObject(file) || !str(file.path)) return undefined;
      const path = str(file.path)!;
      const details: Field[] = [{ label: "path", value: oneLine(path) }];
      if (model) details.push({ label: "model", value: oneLine(model) });
      if (typeof parsed.characters === "number") details.push({ label: "text", value: `${parsed.characters} characters` });
      rows.push({
        cells: [cell(str(file.mime) ?? kind, "meta"), cell(path.slice(path.lastIndexOf("/") + 1), "value"),
          typeof file.bytes === "number" ? cell(sizeLabel(file.bytes), "meta") : dash],
        details,
      });
    }
  } else if (str(parsed.status) === "running" && str(parsed.handle) && str(parsed.task_id)) {
    const details: Field[] = [{ label: "task", value: oneLine(str(parsed.task_id)!) }];
    if (model) details.push({ label: "model", value: oneLine(model) });
    rows.push({
      cells: [cell(kind, "meta"), [seg("◐", "accent"), meta(" "), seg(oneLine(`running · ${str(parsed.handle)}`), "accent")],
        typeof parsed.seconds === "number" ? cell(`${parsed.seconds} s`, "meta") : dash],
      details,
    });
  } else return undefined;
  const long = running ? "started · result follows" : plural(rows.length, "file saved", "files saved");
  return table(kind === "image" || kind === "audio" ? kind : "video",
    [{ count: long }, { count: running ? "started" : "saved" }, { count: String(rows.length) }],
    [fixed("type", 12, "left", 1), flex("file", 1, 16), fixed("size", 8, "right")], rows, "(nothing saved)");
}

function todoTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  let done = 0, active = 0;
  const rows: TableRow[] = [];
  for (const todo of parsed) {
    if (!isObject(todo) || !str(todo.where) || !str(todo.status)) return undefined;
    const status = str(todo.status)!;
    const [mark, tone] = ({ pending: ["[ ]", "value"], inprogress: ["◐", "accent"], done: ["[x]", "success"], cancelled: ["⊘", "subtle"] } as Record<string, [string, Tone]>)[status] ?? ["?", "meta"];
    if (status === "done") done++; else if (status === "inprogress") active++;
    const details: Field[] = [];
    for (const [label, key] of [["why", "why"], ["how", "how"], ["expect", "expected_result"]] as const)
      if (str(todo[key]) && squash(str(todo[key])!)) details.push({ label, value: squash(str(todo[key])!) });
    details.push({ label: "state", value: oneLine(status) });
    rows.push({ cells: [[seg(mark, tone)], [seg(oneLine(str(todo.where)!), status === "done" || status === "cancelled" ? "meta" : "value", status === "inprogress")], cell(squash(str(todo.why) ?? ""), "meta")], details });
  }
  const todos = plural(rows.length, "todo", "todos");
  return table("todos", [{ count: `${todos} · ${done} done · ${active} active` }, { count: todos }, { count: String(rows.length) }],
    [fixed("", 3), flex("where", 2, 14), { ...flex("why", 1, 14), drop: 1 }], rows, "(no todos)");
}

const MCP_NAME = 14;
const mcpState = (state: string): [string, Tone] => ({
  connected: ["●", "success"], connecting: ["◐", "warn"], disabled: ["◌", "subtle"], error: ["✗", "error"],
  disconnected: ["○", "subtle"], timeout: ["⏱", "warn"], pending: ["·", "subtle"],
} as Record<string, [string, Tone]>)[state] ?? ["?", "meta"];

function mcpStatusTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  let connected = 0, failing = 0;
  const rows: TableRow[] = [];
  for (const server of parsed) {
    if (!isObject(server) || !str(server.name) || !str(server.state)) return undefined;
    const name = str(server.name)!, state = str(server.state)!;
    const [glyph, tone] = mcpState(state);
    if (state === "connected") connected++; else if (["error", "disconnected", "timeout"].includes(state)) failing++;
    const message = str(server.message) ? redact(str(server.message)!) : "";
    const tools = typeof server.tool_count === "number" && server.tool_count > 0 ? String(server.tool_count) : "";
    rows.push({
      cells: [[seg(glyph, tone)], cell(name, "value"), [seg(oneLine(state), state === "connected" ? "meta" : tone)], tools ? cell(tools, "value") : dash, message ? cell(message, "error") : []],
      details: [...(chars(name) > MCP_NAME ? [{ label: "server", value: oneLine(name) }] : []), ...(message ? [{ label: "msg", value: message, tone: "error" as Tone }] : [])],
    });
  }
  const servers = plural(rows.length, "server", "servers");
  return table("mcp servers", [{ count: `${servers} · ${connected} connected · ${failing} failing` }, { count: servers }, { count: String(rows.length) }],
    [fixed("", 1), fixed("server", MCP_NAME), fixed("state", 12, "left", 2), fixed("tools", 5, "right", 1), { ...flex("message", 1, 12), drop: 3 }], rows, "(no MCP servers configured)");
}

function mcpToolsTable(parsed: Json): Card | undefined {
  if (!Array.isArray(parsed.tools)) return undefined;
  const rows: TableRow[] = [];
  for (const tool of parsed.tools) {
    if (!isObject(tool) || !str(tool.name)) return undefined;
    const about = squash(str(tool.description) ?? "");
    rows.push({ cells: [cell(str(tool.name)!, "value"), cell(str(tool.server) ?? "", "accent"), cell(about, "meta")], details: about ? [{ label: "about", value: about }] : [] });
  }
  const total = typeof parsed.total === "number" ? parsed.total : undefined;
  const more = str(parsed.next_cursor) !== undefined;
  const long = total !== undefined && total > rows.length ? `${rows.length} of ${total} tools${more ? " · more" : ""}` : plural(rows.length, "tool", "tools");
  const facts: Field[] = more && total !== undefined ? [{ label: "more", value: `${Math.max(0, total - rows.length)} more tools match`, tone: "warn" }] : [];
  return table("mcp tools", [{ count: long }, { count: String(rows.length) }],
    [flex("tool", 2, 16), fixed("server", 10, "left", 2), { ...flex("description", 3, 16), drop: 1 }], rows, "(no matching tools)", facts);
}

function bashListTable(parsed: unknown): Card | undefined {
  if (!Array.isArray(parsed)) return undefined;
  let running = 0;
  const rows: TableRow[] = [];
  for (const process of parsed) {
    if (!isObject(process) || !str(process.handle) || !str(process.status)) return undefined;
    const status = str(process.status)!, code = typeof process.exit_code === "number" ? process.exit_code : undefined;
    const badge = (glyph: string, tone: Tone, word: string): Cell => [seg(glyph, tone), meta(" "), seg(oneLine(word), tone)];
    if (status === "running") running++;
    const state = status === "running" ? badge("◐", "accent", "running")
      : status === "exited" ? code === 0 ? badge("✓", "success", "exited") : code === undefined ? badge("○", "meta", "exited") : badge("✗", "error", `exit ${code}`)
      : status === "timed_out" ? badge("⏱", "warn", "timed out") : status === "killed" ? badge("⊘", "subtle", "killed")
      : status === "failed" ? badge("✗", "error", "failed") : badge("?", "meta", status);
    const started = typeof process.started_at === "number" ? new Date(process.started_at) : undefined;
    const pad = (n: number) => String(n).padStart(2, "0");
    rows.push({
      cells: [cell(str(process.handle)!, "value"), state, started ? cell(`${pad(started.getMonth() + 1)}-${pad(started.getDate())} ${pad(started.getHours())}:${pad(started.getMinutes())}`, "meta") : dash,
        typeof process.bytes_total === "number" ? cell(sizeLabel(process.bytes_total), "meta") : dash],
      details: [{ label: "handle", value: oneLine(str(process.handle)!) }],
    });
  }
  const all = plural(rows.length, "process", "processes");
  return table("processes", [{ count: running > 0 ? `${all} · ${running} running` : all }, { count: all }, { count: String(rows.length) }],
    [flex("handle", 1, 12), fixed("status", 12), fixed("started", 11, "right", 1), fixed("output", 8, "right", 2)], rows, "(no background processes)");
}

function flowSearchTable(parsed: Json): Card | undefined {
  if (!Array.isArray(parsed.items)) return undefined;
  const rows: TableRow[] = [];
  for (const item of parsed.items) {
    if (!isObject(item) || !str(item.ref)) return undefined;
    const about = squash(str(item.summary) ?? "");
    rows.push({
      cells: [cell(str(item.ref)!, "value"), cell(str(item.scope) ?? "", "meta"), cell(about, "meta")],
      details: [...(str(item.source_path) ? [{ label: "path", value: oneLine(str(item.source_path)!) }] : []), ...(about ? [{ label: "about", value: about }] : [])],
    });
  }
  const count = plural(rows.length, "flow", "flows");
  return table("flow search", header(count), [flex("flow", 2, 16), fixed("scope", 7, "left", 2), { ...flex("summary", 3, 16), drop: 1 }], rows, "(no flows match)");
}

/** The columns that fit `body` characters, with their widths; columns drop by priority, flex columns share the rest. */
export function pickColumns(columns: readonly Column[], rows: readonly TableRow[], body: number): { index: number; width: number }[] {
  const GAP = 2;
  const cellWidth = (cellValue: Cell | undefined) => (cellValue ?? []).reduce((sum, part) => sum + chars(part.text), 0);
  const natural = (index: number) => {
    const column = columns[index]!;
    if ("flex" in column.size) return column.size.min;
    return Math.min(column.size.fixed, Math.max(chars(column.label), ...rows.map(row => cellWidth(row.cells[index]))));
  };
  let used = columns.map((_, index) => index).filter(index => rows.some(row => cellWidth(row.cells[index]) > 0));
  const need = (list: number[]) => list.reduce((sum, index) => sum + natural(index), 0) + GAP * Math.max(0, list.length - 1);
  while (need(used) > body) {
    const drop = used.filter(index => columns[index]!.drop > 0).sort((a, b) => columns[b]!.drop - columns[a]!.drop || b - a)[0];
    if (drop === undefined) break;
    used = used.filter(index => index !== drop);
  }
  const widths = used.map(natural);
  const needed = need(used);
  const flexible = used.map((index, slot) => ({ index, slot })).filter(({ index }) => "flex" in columns[index]!.size);
  if (needed < body && flexible.length) {
    const weight = (index: number) => Math.max(1, (columns[index]!.size as { flex: number }).flex);
    const total = flexible.reduce((sum, { index }) => sum + weight(index), 0);
    const extra = body - needed;
    let given = 0;
    flexible.forEach(({ index, slot }, at) => {
      const add = at === flexible.length - 1 ? extra - given : Math.floor(extra * weight(index) / total);
      given += add;
      widths[slot]! += add;
    });
  } else if (needed > body) {
    // Only columns that never drop are left and they do not fit: shrink the widest one.
    for (let over = needed - body; over > 0;) {
      let widest = 0;
      widths.forEach((width, slot) => { if (width > widths[widest]!) widest = slot; });
      if (widths[widest]! <= 1) break;
      widths[widest]!--;
      over--;
    }
  }
  return used.map((index, slot) => ({ index, width: widths[slot]! }));
}

// ---------- fs.read / fs.list / fs.grep ----------

/**
 * Cards for the three file tools, as the terminal draws them (output.rs `render_fs_detail`, :5663 header, :5405
 * `render_fs_source_rows`, :5485 `render_fs_grep_rows`; the data from history.rs `restore_fs_item`, :1343):
 * `◇ read <path>` with `lines a–b / N`, `◇ list <path>` with `N entries`, `◇ search <pattern>` with `N matches · <path>`,
 * numbered source rows with a `›` on the matched line, and `✗ error <path>` for a failure.
 * shortcut: the page gets a 2048-byte preview, so a long list or search shows the complete entries inside it and says
 * so; the rest is behind Full output. Upgrade when the daemon sends the whole result.
 */
const FS_TOOLS = new Set(["fs.read", "fs.list", "fs.grep"]);

const inputString = (input: Json | undefined, key: string): string | undefined => {
  const value = input?.[key];
  return typeof value === "string" && value !== "" ? oneLine(value) : undefined;
};

/** Source lines as `›  12 │ text`: the number column is as wide as the last number, the matched line carries `›`. */
function sourceRows(lines: readonly string[], start: number, matched?: number): Row[] {
  const digits = String(Math.max(1, start + lines.length - 1)).length;
  return lines.map((line, at): Row => {
    const number = start + at;
    const hit = number === matched;
    return [seg(`${hit ? "›" : " "}${String(number).padStart(digits)} │ `, hit ? "accent" : "meta"), seg(lineText(line), "value")];
  });
}

/** The complete `{…}` elements of a JSON array that may be cut short, in order. */
function completeObjects(text: string): unknown[] {
  const out: unknown[] = [];
  let depth = 0, start = -1, inString = false, escaped = false;
  for (let at = Math.max(0, text.indexOf("[") + 1); at < text.length; at++) {
    const char = text[at]!;
    if (inString) { if (escaped) escaped = false; else if (char === "\\") escaped = true; else if (char === '"') inString = false; continue; }
    if (char === '"') inString = true;
    else if (char === "{") { if (depth === 0) start = at; depth++; }
    else if (char === "}" && depth > 0 && --depth === 0 && start >= 0) {
      try { out.push(JSON.parse(text.slice(start, at + 1))); } catch { /* a broken element is left out */ }
      start = -1;
    }
  }
  return out;
}

/** The complete strings of a JSON array of strings that may be cut short. */
function completeStrings(text: string): string[] {
  const out: string[] = [];
  const pattern = /"((?:[^"\\]|\\.)*)"/gy;
  pattern.lastIndex = Math.max(0, text.indexOf("[") + 1);
  for (let found = pattern.exec(text); found; found = pattern.exec(text)) {
    try { out.push(JSON.parse(`"${found[1]}"`) as string); } catch { break; }
    while (text[pattern.lastIndex] === "," || text[pattern.lastIndex] === " ") pattern.lastIndex++;
  }
  return out;
}

const stringList = (value: unknown): string[] | undefined =>
  Array.isArray(value) && value.every(item => typeof item === "string") ? value as string[] : undefined;

function fsCard(name: string, content: string, clipped: boolean, input: Json | undefined, failed: boolean): Card | undefined {
  const path = inputString(input, "path");
  if (failed) {
    const lines = safeText(content).split("\n").slice(0, BODY_LINES).map(line => take(line.trimEnd(), MAX_LINE_CHARS));
    const rows = lines.some(Boolean) ? lines.map((line): Row => [seg(line, "error")]) : [[meta("(empty output)")]];
    // A failed call names the tool once: on the right, unless the title already is the tool.
    return summary("✗", "error", path ?? name, "error", path ? [meta(name)] : [], rows);
  }
  const more = clipped ? "+" : "";
  const note: Row[] = clipped ? [[meta("… preview clipped · Full output has the rest")]] : [];
  let parsed: unknown;
  try { parsed = JSON.parse(content); } catch { parsed = undefined; }
  if (name === "fs.read") {
    // A sliced read starts with `[fs.read(<path>): lines a-b of N]`.
    const slice = /^\[fs\.read\((.*)\): lines (\d+)-\d+ of (\d+)\]\n/s.exec(content);
    const start = slice ? Number(slice[2]) : 1;
    const total = slice ? Number(slice[3]) : undefined;
    const body = slice ? content.slice(slice[0].length) : content;
    const lines = body === "" ? [] : body.replace(/\n$/, "").split("\n").slice(0, BODY_LINES);
    const end = start + Math.max(0, lines.length - 1);
    const known = total ?? (clipped ? undefined : lines.length);
    const right = lines.length === 0 ? "0 lines" : known === undefined ? `${lines.length} lines` : `lines ${start}–${end} / ${known}`;
    return summary("◇", "read", slice?.[1] ? oneLine(slice[1]) : path ?? "file", "accent",
      [meta(clipped ? `${right} · truncated` : right)],
      lines.length === 0 ? [[meta("(empty file)")]] : [...sourceRows(safeText(lines.join("\n")).split("\n"), start), ...note]);
  }
  if (name === "fs.list") {
    const entries = stringList(parsed) ?? (parsed === undefined ? completeStrings(content) : undefined);
    if (!entries) return undefined;
    const unit = entries.length === 1 && !clipped ? "entry" : "entries";
    return summary("◇", "list", path ?? ".", "accent", [meta(`${entries.length}${more} ${unit}`)],
      entries.length === 0 ? [[meta("(empty directory)")]] : [...entries.map((entry): Row => [seg(lineText(safeText(entry)), "value")]), ...note]);
  }
  const hits = (Array.isArray(parsed) ? parsed : parsed === undefined ? completeObjects(content) : undefined)
    ?.flatMap((hit): { file: string; line: number; before: string[]; matched: string; after: string[] }[] => {
      if (!isObject(hit) || typeof hit.file !== "string" || typeof hit.line !== "number" || typeof hit.match !== "string") return [];
      return [{ file: hit.file, line: hit.line, before: stringList(hit.before) ?? [], matched: hit.match, after: stringList(hit.after) ?? [] }];
    });
  if (!hits) return undefined;
  const rows: Row[] = [];
  let previous: string | undefined;
  for (const hit of hits) {
    if (hit.file !== previous) { rows.push([seg(lineText(safeText(hit.file)), "accent", true)]); previous = hit.file; }
    const snippet = [...hit.before, hit.matched, ...hit.after].map(line => safeText(line));
    rows.push(...sourceRows(snippet, Math.max(1, hit.line - hit.before.length), hit.line));
  }
  const unit = hits.length === 1 && !clipped ? "match" : "matches";
  return summary("◇", "search", inputString(input, "pattern") ?? "", "accent",
    [meta(`${hits.length}${more} ${unit}${path ? ` · ${path}` : ""}`)],
    hits.length === 0 ? [[meta("No matches")]] : [...rows, ...note]);
}

// ---------- entry ----------

/** Which tool made a result that arrived without a call, from its shape. Only unmistakable shapes match. */
export function inferTool(parsed: unknown, text: string): string | undefined {
  if (text.trimStart().startsWith("# Plan:")) return "plan.read";
  if (Array.isArray(parsed)) {
    const first = parsed[0];
    if (!isObject(first)) return undefined;
    if ("title" in first && "url" in first) return "web.search";
    if ("name" in first && "current" in first) return "git.branch.list";
    if ("name" in first && "state" in first) return "mcp.status";
    if ("where" in first && "status" in first) return "todo.list";
    if ("handle" in first && "status" in first) return "bash.list";
    if ("name" in first && "url" in first) return "git.remote.list";
    return undefined;
  }
  if (!isObject(parsed)) return undefined;
  if (str(parsed.diff)) return "git.diff";
  if (typeof parsed.ok === "boolean" && typeof parsed.output === "string") return "git.push";
  if (typeof parsed.valid === "boolean" && Array.isArray(parsed.errors)) return "flow.check";
  if (typeof parsed.exit === "number" && ("cmd" in parsed || "framework" in parsed)) return "test.run";
  if (typeof parsed.status === "number" && typeof parsed.body === "string") return "web.fetch";
  if (typeof parsed.chunk === "string" && "status" in parsed) return "bash.output";
  if (typeof parsed.chunk === "string") return "flow.output";
  if ("completion" in parsed) return "flow.result";
  if (Array.isArray(parsed.staged) && Array.isArray(parsed.unstaged)) return "git.status";
  if (Array.isArray(parsed.commits)) return "git.log";
  if (Array.isArray(parsed.tools)) return "mcp.tools";
  if ("handle" in parsed && ("exit_code" in parsed || typeof parsed.status === "string")) return "bash.spawn";
  return undefined;
}

function tableFor(tool: string, parsed: unknown): Card | undefined {
  switch (tool) {
    case "git.status": return isObject(parsed) ? gitStatusTable(parsed) : undefined;
    case "git.branch.list": return gitBranchTable(parsed);
    case "git.tag.list": return gitTagTable(parsed);
    case "git.remote.list": return gitRemoteTable(parsed);
    case "git.log": return isObject(parsed) ? gitLogTable(parsed) : undefined;
    case "web.search": return webSearchTable(parsed);
    case "image.generate": case "audio.generate": case "video.generate": return mediaTable(parsed);
    case "memory.todo.list": case "todo.list": return todoTable(parsed);
    case "mcp.status": return mcpStatusTable(parsed);
    case "mcp.tools": return isObject(parsed) ? mcpToolsTable(parsed) : undefined;
    case "bash.list": return bashListTable(parsed);
    case "flow.search": return isObject(parsed) ? flowSearchTable(parsed) : undefined;
    default: return undefined;
  }
}

function objectCard(tool: string, parsed: Json): Card | undefined {
  switch (tool) {
    case "test.run": return testRunCard(parsed);
    case "git.push": return gitPushCard(parsed);
    case "flow.check": return flowCheckCard(parsed);
    case "web.fetch": return webFetchCard(parsed);
    case "hunk.apply": return hunkApplyCard(parsed);
    case "bash.output": return bashOutputCard(parsed);
    case "flow.result": return flowResultCard(parsed);
    case "flow.output": return answerCard(parsed);
    case "flow.spawn": return answerCard(parsed);
    case "bash.spawn": case "bash.status": return bashCard(parsed);
    default: return undefined;
  }
}

function textCard(lines: string[], clipped: boolean, failed: boolean): Card {
  return { kind: "text", lines, clipped, failed };
}

/**
 * The card for a result. `tool` is the name of the call the result belongs to, when known; otherwise it
 * is read from the shape. A result that is not JSON, or JSON cut at the preview limit, is cleaned text.
 */
export function buildCard(tool: string | undefined, result: ResultInput, input?: Json): Card {
  const content = result.preview ?? "";
  const clipped = result.clipped === true;
  const textual = () => {
    const lines = safeText(content).split("\n").slice(0, BODY_LINES).map(line => take(line.trimEnd(), MAX_LINE_CHARS));
    // JSON cut at the preview limit still shows its failure key, as on the row.
    return textCard(lines, clipped || content.split("\n").length > BODY_LINES, result.failed || resultFailure(name, result) !== undefined);
  };
  let parsed: unknown;
  try { parsed = JSON.parse(content); } catch { parsed = undefined; }
  const name = tool ?? inferTool(parsed, content);
  if (name && FS_TOOLS.has(name)) {
    const card = fsCard(name, content, clipped, input, result.failed);
    if (card) return card;
  }
  if (result.failed) {
    // The tool's own error: plain text, or an MCP result with `is_error`.
    const message = isObject(parsed) && name?.startsWith("mcp.") ? mcpText(parsed) || "The MCP tool reported an error" : content;
    const lines = safeText(message).split("\n").slice(0, BODY_LINES).map(line => take(line.trimEnd(), MAX_LINE_CHARS));
    return summary("✗", "failed", name ?? "", "error", [], lines.length && lines.some(Boolean) ? lines.map((line): Row => [seg(line, "error")]) : [[meta("(no message)")]]);
  }
  if (name === "plan.read" || name === "plan.tick") return planCard(content) ?? textual();
  if (parsed === undefined) return textual();
  if (name) {
    const listed = tableFor(name, parsed);
    if (listed) return listed;
    if (name.startsWith("mcp.")) {
      if (isObject(parsed) && softFailure(name, parsed)) return summary("✗", "failed", name, "error", [], mcpText(parsed).split("\n").map((line): Row => [seg(safeText(line), "error")]));
      const card = isObject(parsed) ? mcpCard(name, parsed) : undefined;
      if (card) return card;
    }
    if (isObject(parsed)) {
      const typed = objectCard(name, parsed) ?? diffCard(name, parsed);
      if (typed) return typed;
    }
  }
  return genericCard(name ?? "result", maskSecrets(parsed)) ?? textual();
}

/**
 * The name of the tool that made a result: the daemon's `tool`, else the name of the call it is linked to, and
 * only without either read from the shape. A name that is known is never second-guessed by the shape.
 */
export function resolveTool(tool: string | undefined, preview: string | null | undefined, reported?: string | null): string | undefined {
  if (reported) return reported;
  if (tool) return tool;
  let parsed: unknown;
  try { parsed = JSON.parse(preview ?? ""); } catch { parsed = undefined; }
  return inferTool(parsed, preview ?? "");
}

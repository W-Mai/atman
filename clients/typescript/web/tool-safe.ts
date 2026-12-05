/**
 * What may be drawn from a tool result. Every value comes from a tool or an MCP server, so text loses
 * its terminal control codes and credentials are hidden before anything reaches the page.
 * Ports of `clean_text`, `is_secret_key`, `safe_url` and `redact` in crates/atman-tui/src/history
 * (summary.rs, table/lists.rs); keep the rules in step with those.
 */

export const HIDDEN = "••••••••";

/**
 * Keeps newlines and tabs and drops every other control character and terminal escape sequence
 * (CSI, string sequences such as OSC title and link, ESC plus one character). A bare carriage return
 * starts the line again, so a progress bar keeps its last state. Bidirectional overrides and isolates
 * are dropped because they reorder what the reader sees.
 */
export function cleanText(text: string): string {
  let out = "";
  let lineStart = 0;
  let restart = false;
  const chars = Array.from(text);
  const skipCsi = (from: number): number => {
    let i = from;
    while (i < chars.length) {
      const code = chars[i++]!.codePointAt(0)!;
      if (code >= 0x40 && code <= 0x7e) break;
    }
    return i;
  };
  const skipString = (from: number): number => {
    let i = from;
    while (i < chars.length) {
      const c = chars[i++]!;
      if (c === "\u0007" || c === "\u009c") break;
      if (c === "\u001b" && chars[i] === "\\") { i++; break; }
    }
    return i;
  };
  for (let i = 0; i < chars.length;) {
    const c = chars[i++]!;
    const code = c.codePointAt(0)!;
    if (c === "\u001b") {
      const next = chars[i++];
      if (next === "[") i = skipCsi(i);
      else if (next === "]" || next === "P" || next === "_" || next === "^" || next === "X") i = skipString(i);
    } else if (c === "\u009b") i = skipCsi(i);
    else if (c === "\u009d" || c === "\u0090" || c === "\u009f" || c === "\u009e" || c === "\u0098") i = skipString(i);
    else if (c === "\r") restart = chars[i] !== "\n";
    else if (c === "\n") { restart = false; out += c; lineStart = out.length; }
    else if ((code >= 0x202a && code <= 0x202e) || (code >= 0x2066 && code <= 0x2069)) continue;
    else if (c !== "\t" && (code < 0x20 || (code >= 0x7f && code <= 0x9f))) continue;
    else {
      if (restart) { out = out.slice(0, lineStart); restart = false; }
      out += c;
    }
  }
  return out;
}

const oneLine = (text: string) => cleanText(text).replace(/[\n\t]/g, " ");
const plain = (key: string) => key.replace(/[^\p{L}\p{N}]/gu, "").toLowerCase();

const SECRET_WORDS = ["secret", "password", "passwd", "passphrase", "authorization", "apikey", "privatekey", "sshkey",
  "accesskey", "credential", "cookie", "bearer", "sessionid", "jwt"];

/**
 * True for a field name that carries a credential: `spawn_token`, `api_key`, `Authorization`. Separators
 * and case are ignored. `max_tokens` is a count, so a name matches `token` only at its end; `auth`, `pwd`,
 * `otp` and `pin` match only as the whole name. A plain `key` is a map key and stays visible.
 */
export function isSecretKey(key: string): boolean {
  const name = plain(key);
  return name.endsWith("token") || ["auth", "pwd", "otp", "pin"].includes(name) || SECRET_WORDS.some(word => name.includes(word));
}

/** Names that only mean something in a URL: signatures, `code`, `key` and `sas`. */
function urlSecretKey(key: string): boolean {
  return isSecretKey(key) || ["sig", "signature", "xamzsignature", "code", "key", "sas"].includes(plain(key));
}

const hidePairs = (pairs: string) => pairs.split("&").map(pair => {
  const at = pair.indexOf("=");
  return at >= 0 && urlSecretKey(pair.slice(0, at)) ? `${pair.slice(0, at)}=${HIDDEN}` : pair;
}).join("&");

/** A URL without its login and without the value of any secret query or fragment parameter. */
export function safeUrl(url: string): string {
  let text = oneLine(url);
  let fragment: string | undefined;
  const hash = text.indexOf("#");
  if (hash >= 0) { fragment = hidePairs(text.slice(hash + 1)); text = text.slice(0, hash); }
  let query: string | undefined;
  const mark = text.indexOf("?");
  if (mark >= 0) { query = text.slice(mark + 1); text = text.slice(0, mark); }
  const scheme = text.indexOf("://");
  if (scheme >= 0) {
    const rest = text.slice(scheme + 3);
    const slash = rest.indexOf("/");
    const authority = slash < 0 ? rest : rest.slice(0, slash);
    text = `${text.slice(0, scheme + 3)}${authority.slice(authority.lastIndexOf("@") + 1)}${slash < 0 ? "" : rest.slice(slash)}`;
  }
  return text + (query === undefined ? "" : `?${hidePairs(query)}`) + (fragment === undefined ? "" : `#${fragment}`);
}

/** A value that is one whole URL gets `safeUrl`; any other text is returned as it is. */
export function urlSafeText(text: string): string {
  const url = text.trim();
  return url.includes("://") && !/\s/.test(url) ? safeUrl(url) : text;
}

/**
 * Text with credentials hidden: URL logins, `key=value` words with a secret key, the word after Bearer or Basic.
 * Only those shapes. Flags (`--password x`), quoted values and `Header: value` are not handled here; the daemon's
 * `redact_line` (crates/atman-runtime/src/presentation.rs) is the masker, and this is a guard for text it sent.
 */
export function redact(text: string): string {
  let hideNext = false;
  return oneLine(text).split(/\s+/).filter(Boolean).map(word => {
    if (hideNext) { hideNext = false; if (Array.from(word).length >= 8) return HIDDEN; }
    if (/^(bearer|basic)$/i.test(word)) hideNext = true;
    if (word.includes("://")) return safeUrl(word);
    const at = word.indexOf("=");
    return at >= 0 && isSecretKey(word.slice(0, at)) ? `${word.slice(0, at)}=${HIDDEN}` : word;
  }).join(" ");
}

/** The value of every secret key hidden, at any depth. */
export function maskSecrets(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(maskSecrets);
  if (value !== null && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, isSecretKey(key) ? HIDDEN : maskSecrets(inner)]));
  return value;
}

/**
 * The text of a tool call or a tool result as the page may show it: an intent is model-written (`redact`),
 * a result comes from a tool (`safeText`). Other parts are returned as they are. The reader and the Work
 * header use this, so they agree with the call row.
 */
export function safePartText(part: Readonly<{ kind: string; name?: string; intent?: string | null; preview?: string | null; text?: string }>): string {
  if (part.kind === "tool_result") return safeText(part.preview ?? "");
  if (part.kind === "tool_call") return redact(part.intent || part.name || "");
  return part.kind === "image" ? "" : part.text ?? "";
}

const SCHEME = /[a-z0-9+.-]/i;
const LETTER = /[a-z]/i;
const URL_END = /[\s"'<>\\]/;

/**
 * Applies `fn` to every `scheme://rest` in the text. Same matches as /[a-z][a-z0-9+.-]*:\/\/[^\s"'<>\\]+/gi,
 * but found from each `://` outward, so a long run of letters is read once, not once per letter.
 */
function mapUrls(text: string, fn: (url: string) => string): string {
  let out = "", done = 0, from = 0;
  for (;;) {
    const at = text.indexOf("://", from);
    if (at < 0) break;
    from = at + 3;
    let start = at;
    while (start > done && SCHEME.test(text[start - 1]!)) start--;
    while (start < at && !LETTER.test(text[start]!)) start++;
    let end = at + 3;
    while (end < text.length && !URL_END.test(text[end]!)) end++;
    if (start === at || end === at + 3) continue;
    out += text.slice(done, start) + fn(text.slice(start, end));
    done = from = end;
  }
  return out + text.slice(done);
}
// `"key": "value"` with a closing quote, or a value cut off by the preview limit, or a bare number.
const jsonPair = /"((?:[^"\\]|\\.)*)"(\s*:\s*)(?:"(?:[^"\\]|\\.)*(?:"|$)|-?\d[\w.+-]*)/g;

/**
 * Text we cannot read as JSON (a preview cut at 2048 bytes, a page of a long output, plain command output)
 * with control codes removed, secret JSON members hidden and URLs without login or secret parameters.
 */
export function safeText(text: string): string {
  return mapUrls(cleanText(text)
    .replace(jsonPair, (whole, key: string, colon: string) => isSecretKey(key) ? `"${key}"${colon}"${HIDDEN}"` : whole), safeUrl);
}

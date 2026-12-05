import { expect, test } from "bun:test";
import { HIDDEN, cleanText, isSecretKey, maskSecrets, redact, safeText, safeUrl, urlSafeText } from "../web/tool-safe.ts";

const ESC = "\u001b";

test("terminal escape sequences, control characters and bidi overrides are removed", () => {
  expect(cleanText(`${ESC}[31mred${ESC}[0m plain`)).toBe("red plain");
  expect(cleanText(`a${ESC}]0;title\u0007b`)).toBe("ab");
  expect(cleanText(`a${ESC}]8;;http://x${ESC}\\link${ESC}]8;;${ESC}\\`)).toBe("alink");
  expect(cleanText(`a\u009b31mb\u009d0;t\u009cc`)).toBe("abc");
  expect(cleanText(`a${ESC}Pq data${ESC}\\b`)).toBe("ab");
  expect(cleanText(`a${ESC}7b`)).toBe("ab");
  expect(cleanText("a\u0000b\u0007c\u007fd")).toBe("abcd");
  expect(cleanText("a\u202eb\u2066c\u2069d")).toBe("abcd");
  expect(cleanText("keep\ttabs\nand lines")).toBe("keep\ttabs\nand lines");
});

test("a bare carriage return restarts the line and CRLF keeps it", () => {
  expect(cleanText("10%\r50%\r100%")).toBe("100%");
  expect(cleanText("a\nold\rnew\nb")).toBe("a\nnew\nb");
  expect(cleanText("line\r\nnext")).toBe("line\nnext");
});

test("credential field names are found by their ending or word, counts are not", () => {
  for (const key of ["spawn_token", "api_key", "apiKey", "private-key", "Authorization", "password", "auth", "client_secret", "Set-Cookie", "session_id"])
    expect(isSecretKey(key)).toBe(true);
  for (const key of ["max_tokens", "key", "tokens", "author", "pinned", "path", "name"])
    expect(isSecretKey(key)).toBe(false);
});

test("URL logins and secret query and fragment values are hidden", () => {
  expect(safeUrl("https://user:pw@host.example/a/b?x=1&token=abc&sig=zz#access_token=q&k=v"))
    .toBe(`https://host.example/a/b?x=1&token=${HIDDEN}&sig=${HIDDEN}#access_token=${HIDDEN}&k=v`);
  expect(safeUrl("https://host.example/?code=9&page=2")).toBe(`https://host.example/?code=${HIDDEN}&page=2`);
  expect(safeUrl("git@host:repo")).toBe("git@host:repo");
  expect(urlSafeText("  https://u:p@h.example/x  ")).toBe("https://h.example/x");
  expect(urlSafeText("see https://u:p@h.example/x")).toBe("see https://u:p@h.example/x");
});

test("redact hides logins, secret pairs and the word after Bearer, and keeps counts", () => {
  const shown = redact("spawn failed API_KEY=abc --token=xyz url https://u:p@h.example/x?password=1 Authorization: Bearer abcdefgh12345 max_tokens=5 Basic usage");
  for (const secret of ["abc ", "xyz", "u:p", "password=1", "abcdefgh12345"]) expect(shown).not.toContain(secret);
  expect(shown).toContain(`API_KEY=${HIDDEN}`);
  expect(shown).toContain(`--token=${HIDDEN}`);
  expect(shown).toContain("max_tokens=5");
  expect(shown).toContain("Basic usage");
  expect(shown).toContain(`https://h.example/x?password=${HIDDEN}`);
});

test("secret members are hidden at any depth", () => {
  expect(maskSecrets({ a: 1, env: { API_KEY: "k", list: [{ password: "p", name: "n" }] }, token: "t" }))
    .toEqual({ a: 1, env: { API_KEY: HIDDEN, list: [{ password: HIDDEN, name: "n" }] }, token: HIDDEN });
});

test("raw text that is not valid JSON still loses secret members, URL logins and escapes", () => {
  const cut = `{"name":"srv","env":{"API_KEY":"sk-live-123","path":"/bin"},"url":"https://u:p@h.example/x?token=abc","password":"unfini`;
  const shown = safeText(`${ESC}[1m${cut}`);
  for (const secret of ["sk-live-123", "u:p", "token=abc", "unfini", ESC]) expect(shown).not.toContain(secret);
  expect(shown).toContain(`"API_KEY":"${HIDDEN}"`);
  expect(shown).toContain(`"path":"/bin"`);
  expect(shown).toContain(`"password":"${HIDDEN}"`);
  expect(safeText(`{"pin": 1234, "count": 5}`)).toBe(`{"pin": "${HIDDEN}", "count": 5}`);
});

test("the call row shows the intent and action label with credentials hidden", async () => {
  const { readFileSync } = await import("node:fs");
  const pane = readFileSync(new URL("../web/ConversationPane.svelte", import.meta.url), "utf8");
  expect(pane).toContain("redact(call.intent && call.intent !== call.name ? call.intent : call.action_label || call.name)");
  expect(pane).toContain("redact(call.action_label)");
  expect(redact("deploy --token=abc123 to https://u:p@h.example/x")).toBe(`deploy --token=${HIDDEN} to https://h.example/x`);
});

test("the reader and the Work header show a call intent and a result as the call row does", async () => {
  const { safePartText } = await import("../web/tool-safe.ts");
  const { readFileSync } = await import("node:fs");
  const secret = "S3CR3T-VALUE-9f8e7d";
  expect(safePartText({ kind: "tool_call", name: "web.fetch", intent: `fetch https://u:${secret}@h/x?token=${secret} ${ESC}[31mnow\u202e` })).toBe(`fetch https://h/x?token=${HIDDEN} now`);
  expect(safePartText({ kind: "tool_call", name: "bash.spawn", intent: "" })).toBe("bash.spawn");
  expect(safePartText({ kind: "tool_result", preview: `${ESC}[31m{"password":"${secret}"} https://u:p@h/\u202e` })).toBe(`{"password":"${HIDDEN}"} https://h/`);
  expect(safePartText({ kind: "text", text: "plain https://h/?token=a" })).toBe("plain https://h/?token=a");
  expect(safePartText({ kind: "image" })).toBe("");
  // Both places call the shared function instead of reading the raw fields.
  const web = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
  expect(web("TranscriptReader.svelte")).toContain("safePartText(part)");
  expect(web("WorkFold.svelte")).toContain("redact(part.intent)");
});

test("URLs in text are found as before, and a long run of letters is read once", () => {
  // Same matches as the plain regex on mixed input: bare scheme, digits first, empty rest, two in a row.
  const pieces = ["a", "B", "9", "+", ".", "-", ":", "/", "//", "://", " ", "\"", "x", "http", "h1"];
  let seed = 7;
  const next = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) % pieces.length;
  for (let n = 0; n < 400; n++) {
    const text = Array.from({ length: 1 + (n % 14) }, () => pieces[next()]).join("");
    const wrapped = cleanText(text).replace(/[a-z][a-z0-9+.-]*:\/\/[^\s"'<>\\]+/gi, url => safeUrl(url));
    expect(safeText(text)).toBe(wrapped);
  }
  expect(safeText("9http://u:p@h/x")).toBe("9http://h/x");
  expect(safeText("a://u:p@h/ b://u:p@h/")).toBe("a://h/ b://h/");
  const started = performance.now();
  safeText("a".repeat(262144));
  safeText("a.b-c+d".repeat(37000));
  safeText("a://".repeat(60000));
  expect(performance.now() - started).toBeLessThan(1500);
});

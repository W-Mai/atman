import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

/** Text checks on the style sheets: the user's visual rules live in CSS, which no other test reads. */
export const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
export const rule = (css: string, selector: string): string => {
  const start = css.indexOf(selector + " {");
  if (start < 0) throw new Error("missing rule " + selector);
  return css.slice(start, css.indexOf("}", start) + 1);
};

test("a waiting session bar is amber over the whole row and marks the second line with ?", () => {
  const css = read("web/rail.css");
  expect(rule(css, '.session-marker[data-bar="waiting"]')).toMatch(/background: var\(--session-waiting\);/);
  expect(rule(css, '.session-marker[data-bar="waiting"]')).not.toMatch(/gradient|50%/);
  const mark = rule(css, '.session-marker[data-bar="waiting"]::after');
  expect(mark).toMatch(/content: "\?"/);
  // Row padding 4px + a 20px title line: the second line starts at 24px.
  expect(mark).toMatch(/inset-block-start: 24px/);
  expect(mark).toMatch(/line-height: 18px/);
});

test("a collapsed rail has one reveal: the header cell is the rail column with only the mark, and the P block is the way back", () => {
  const shell = read("web/shell.css"), app = read("web/app.css");
  // The brand fits the 2.85rem rail column, so the header needs no column of its own.
  expect(shell).not.toMatch(/projects-collapsed \.topbar/);
  expect(shell).toMatch(/\.shell\.projects-collapsed :is\(button\.sidebar-toggle, \.brand-word\) \{ display: none; \}/);
  expect(app).toMatch(/\.shell\.projects-collapsed \{\s*--projects-width: 2\.85rem/);
  expect(app).toMatch(/\.shell \.projects-reveal button\.icon \{[^}]*inline-size: 100%;[^}]*block-size: 3lh;[^}]*background: var\(--surface\);/);
  expect(app).toMatch(/button\.icon:is\(:hover, :focus-visible\) \{ background: var\(--work-hover\);[^}]*font-weight: 700;/);
});

import { readdirSync } from "node:fs";

const sources = readdirSync(new URL("../web/", import.meta.url)).filter(name => /\.(css|svelte)$/.test(name));
const lines = (filter: (name: string) => boolean = () => true) =>
  sources.filter(filter).flatMap(name => read("web/" + name).split("\n").map((text, i) => ({ name, at: i + 1, text })));

test("colours live in tokens.css; only the terminal emulator keeps its own ANSI palette", () => {
  const colour = /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(|\boklch\(/;
  const bad = lines(name => name !== "tokens.css" && name !== "TerminalPanel.svelte").filter(l => colour.test(l.text)).map(l => `${l.name}:${l.at}`);
  expect(bad).toEqual([]);
});

test("corners are square and the only shadow is the inset accent bar on the selected model", () => {
  const radius = lines().filter(l => /border-radius:/.test(l.text) && !/border-radius:\s*0\s*[;}]/.test(l.text)).map(l => `${l.name}:${l.at}`);
  expect(radius).toEqual([]);
  const shadow = lines().filter(l => /box-shadow:/.test(l.text) && !/box-shadow:\s*none/.test(l.text) && !/box-shadow:\s*inset 2px 0 var\(--accent\)/.test(l.text)).map(l => `${l.name}:${l.at}`);
  expect(shadow).toEqual([]);
  const dropped = lines().filter(l => /text-shadow:|drop-shadow\(/.test(l.text)).map(l => `${l.name}:${l.at}`);
  expect(dropped).toEqual([]);
  expect(read("web/controls.css")).toMatch(/button, input, select, textarea \{ font: inherit; border-radius: 0; box-shadow: none; \}/);
});

test("type uses the 12/13/15/18 scale, inherits, or is the 16px iOS input size", () => {
  const allowed = /var\(--fs(-xs|-m|-l)?\)|\binherit\b|\b1em\b|max\(1rem, 16px\)/;
  const bad = lines().filter(l => /(^|[\s;{])(font-size|font):/.test(l.text) && !allowed.test(l.text)).map(l => `${l.name}:${l.at}`);
  expect(bad).toEqual([]);
});

test("the session bar is half a cell wide, each state has a rule and its colour follows the terminal", () => {
  const rail = read("web/rail.css"), tokens = read("web/tokens.css");
  expect(rule(rail, ".session-marker")).toMatch(/inline-size: 0\.5ch;/);
  for (const bar of ["open", "current", "completed", "cancelled", "failed", "waiting", "running"]) expect(rail).toContain(`.session-marker[data-bar="${bar}"]`);
  expect(rule(rail, '.session-marker[data-bar="current"]')).toMatch(/var\(--accent\)/);
  for (const [token, value] of [["running", "var(--accent)"], ["waiting", "var(--warn)"], ["cancelled", "var(--warn)"], ["failed", "var(--danger)"], ["completed", "var(--project-completion)"]])
    expect(tokens).toContain(`--session-${token}: ${value};`);
  expect(rail).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\.session-marker\[data-bar="running"\] \{ background: var\(--session-running\); animation: none; \}/);
});

test("the composer frame takes the permission colour and everything shares the 96ch reading width", () => {
  const composer = read("web/ConsoleComposer.svelte");
  expect(read("web/tokens.css")).toContain("--read-width: 96ch;");
  expect(rule(composer, "  .input-console,\n  .approval-strip,\n  .attachment-strip,\n  .delivery")).toMatch(/max-inline-size: var\(--read-width\);/);
  const frames: Record<string, string> = { cyan: "var(--accent)", green: "var(--success)", yellow: "var(--warn)", red: "var(--danger)" };
  for (const [name, value] of Object.entries(frames)) expect(composer).toContain(`.input-console[data-trust="${name}"] { --frame: ${value}; }`);
  expect(composer).toContain('.input-console[data-trust="orange"] { --frame: color-mix(in srgb, var(--warn) 65%, var(--danger)); }');
  // The mode label next to the frame uses the frame's colour for the same mode.
  expect(composer).toContain('.trust-mode[data-color="orange"] { color: color-mix(in srgb, var(--warn) 65%, var(--danger)); }');
  expect(read("web/shell.css")).toMatch(/\.transcript \{ max-inline-size: var\(--read-width\); \}/);
});

test("a running turn shows one quiet stop glyph like its neighbours, with no word and no danger colour", () => {
  const composer = read("web/ConsoleComposer.svelte");
  const stop = /<button[^>]*aria-label="Stop current turn"[^>]*>([^<]*)<\/button>/s.exec(composer);
  expect(stop?.[1]).toBe("■");
  expect(stop?.[0]).toContain('title="Stop current turn · Esc"');
  expect(stop?.[0]).toContain('class="console-button"');
  expect(composer).not.toMatch(/console-button\.stop|\.stop \{/);
});

test("the theme switch cycles with a click and the bar state reaches the row", () => {
  expect(read("web/Workbench.svelte")).toMatch(/onclick=\{\(\) => chooseTheme\(nextChoice\(themeChoice\)\)\}/);
  expect(read("web/workspace.ts")).toMatch(/marker\.dataset\.bar = bar;/);
});

test("scrollbars are one thin, square, flat thumb on no track, and nothing overrides them with scrollbar-width", () => {
  const controls = read("web/controls.css");
  const bar = rule(controls, "*::-webkit-scrollbar");
  expect(Number(/width: (\d+)px/.exec(bar)?.[1])).toBeLessThanOrEqual(8);
  expect(rule(controls, "*::-webkit-scrollbar-thumb")).toMatch(/background: var\(--line\); border-radius: 0;/);
  expect(rule(controls, "*::-webkit-scrollbar-track, *::-webkit-scrollbar-corner")).toMatch(/background: transparent/);
  // In Chrome a standard scrollbar-width turns the ::-webkit-scrollbar styling off; only the fallback block may set it.
  const outside = (name: string) => read(`web/${name}`).replace(/@supports not selector\(::-webkit-scrollbar\) \{[^\n]*\}\s*\}/, "");
  const offenders = ["app.css", "rail.css", "shell.css", "hub.css", "controls.css"].filter((name) => /scrollbar-(width|color)/.test(outside(name)));
  expect(offenders).toEqual([]);
});

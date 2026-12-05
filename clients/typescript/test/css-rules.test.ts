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

test("the header grid gives the brand its own width when the rail is collapsed", () => {
  const css = read("web/shell.css");
  expect(css).toMatch(/\.shell\.projects-collapsed \.topbar \{ grid-template-columns: auto minmax\(0, 1fr\) auto; \}/);
  expect(read("web/app.css")).toMatch(/\.shell\.projects-collapsed \{\s*--projects-width: 2\.85rem/);
});

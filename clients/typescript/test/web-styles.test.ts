import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

test("the browser app and the mobile app load the same theme and style sheets", () => {
  const shared = read("web/styles.ts");
  expect([...shared.matchAll(/import "\.\/([\w.-]+)"/g)].map(m => m[1])).toEqual(
    ["theme.ts", "tokens.css", "app.css", "controls.css", "rail.css", "shell.css", "hub.css"]);
  expect(read("web/app.ts")).toMatch(/import "\.\/styles\.ts"/);
  expect(read("mobile/app.ts")).toMatch(/import "\.\.\/web\/styles\.ts"/);
});

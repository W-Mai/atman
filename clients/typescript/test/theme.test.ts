import { expect, test } from "bun:test";
import { nextChoice, parseChoice, resolveTheme, saveChoice, savedChoice, themeKey } from "../web/theme.ts";

function memory(initial?: string) {
  const values = new Map<string, string>(initial === undefined ? [] : [[themeKey, initial]]);
  return { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value); } };
}

test("system follows the operating system, an explicit choice does not", () => {
  expect(resolveTheme("system", true)).toBe("dark");
  expect(resolveTheme("system", false)).toBe("light");
  expect(resolveTheme("dark", false)).toBe("dark");
  expect(resolveTheme("light", true)).toBe("light");
});

test("the switch cycles system, dark, light", () => {
  expect(nextChoice("system")).toBe("dark");
  expect(nextChoice("dark")).toBe("light");
  expect(nextChoice("light")).toBe("system");
});

test("saved values round trip and bad values fall back to system", () => {
  const store = memory();
  expect(savedChoice(store)).toBe("system");
  saveChoice("light", store);
  expect(savedChoice(store)).toBe("light");
  expect(savedChoice(memory("purple"))).toBe("system");
  expect(parseChoice(undefined)).toBe("system");
  const broken = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); } };
  expect(savedChoice(broken)).toBe("system");
  saveChoice("dark", broken);
});

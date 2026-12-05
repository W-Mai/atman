import { expect, test } from "bun:test";
import { chooseTheme, currentChoice, themeKey } from "../web/theme.ts";

/** chooseTheme writes the saved value and the data-theme attribute; both are read back here through fake globals. */
test("choosing a theme saves it and sets data-theme on the page", () => {
  const values = new Map<string, string>();
  const root = { dataset: {} as Record<string, string> };
  Object.assign(globalThis, {
    document: { documentElement: root },
    localStorage: { getItem: (k: string) => values.get(k) ?? null, setItem: (k: string, v: string) => { values.set(k, v); } },
  });
  chooseTheme("dark");
  expect([currentChoice(), values.get(themeKey), root.dataset.theme]).toEqual(["dark", "dark", "dark"]);
  chooseTheme("light");
  expect([currentChoice(), values.get(themeKey), root.dataset.theme]).toEqual(["light", "light", "light"]);
  chooseTheme("system");
  expect([values.get(themeKey), root.dataset.theme]).toEqual(["system", "light"]);
});

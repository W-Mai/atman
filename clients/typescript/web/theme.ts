export type ThemeChoice = "system" | "dark" | "light";
export type ThemeName = "dark" | "light";

export const themeKey = "atman.web.theme";
const choices: readonly ThemeChoice[] = ["system", "dark", "light"];

export function parseChoice(value: unknown): ThemeChoice {
  return choices.includes(value as ThemeChoice) ? (value as ThemeChoice) : "system";
}

export function resolveTheme(choice: ThemeChoice, systemDark: boolean): ThemeName {
  return choice === "system" ? (systemDark ? "dark" : "light") : choice;
}

export function nextChoice(choice: ThemeChoice): ThemeChoice {
  return choices[(choices.indexOf(choice) + 1) % choices.length]!;
}

type Store = Pick<Storage, "getItem" | "setItem">;

function store(): Store | undefined {
  try { return localStorage; } catch { return undefined; }
}

export function savedChoice(from: Store | undefined = store()): ThemeChoice {
  try { return parseChoice(from?.getItem(themeKey)); } catch { return "system"; }
}

export function saveChoice(choice: ThemeChoice, to: Store | undefined = store()): void {
  try { to?.setItem(themeKey, choice); } catch { /* private mode: the choice lasts for this page only */ }
}

const listeners = new Set<(choice: ThemeChoice, theme: ThemeName) => void>();
const media = typeof matchMedia === "function" ? matchMedia("(prefers-color-scheme: dark)") : undefined;
let current: ThemeChoice = typeof document === "undefined" ? "system" : savedChoice();

export function currentTheme(): ThemeName {
  return resolveTheme(current, media?.matches ?? false);
}

export function currentChoice(): ThemeChoice {
  return current;
}

function apply(): void {
  const theme = currentTheme();
  document.documentElement.dataset.theme = theme;
  for (const listener of listeners) listener(current, theme);
}

export function chooseTheme(choice: ThemeChoice): void {
  current = choice;
  saveChoice(choice);
  apply();
}

/** Calls `listener` now and after each change, including a system change while the choice is "system". */
export function observeTheme(listener: (choice: ThemeChoice, theme: ThemeName) => void): () => void {
  listeners.add(listener);
  listener(current, currentTheme());
  return () => { listeners.delete(listener); };
}

if (typeof document !== "undefined") {
  apply();
  media?.addEventListener("change", () => { if (current === "system") apply(); });
}

import { writable } from "svelte/store";
import { trustThemes, type Dtos } from "../src/generated.ts";
import type { ConsoleSettings } from "./composer-settings.ts";

type Theme = Dtos["ComposerTrustTheme"];
const key = "atman.ui.trust-theme";

function known(value: string | null): Theme | undefined {
  return trustThemes.find(row => row.theme === value)?.theme;
}

export const trustAppearance = writable<Theme | undefined>(undefined, set => {
  try { set(known(localStorage.getItem(key))); } catch { /* Use this window's selection. */ }
  const sync = (event: StorageEvent) => {
    if (event.key === key || event.key === null) set(known(event.newValue));
  };
  window.addEventListener("storage", sync);
  return () => window.removeEventListener("storage", sync);
});

export function selectTrustTheme(theme: Theme) {
  trustAppearance.set(theme);
  try { localStorage.setItem(key, theme); } catch { /* Storage can be disabled. */ }
}

export function withTrustTheme(settings: ConsoleSettings | undefined, theme: Theme | undefined): ConsoleSettings | undefined {
  if (!settings?.trust || !theme || theme === settings.trust.theme) return settings;
  const labels = trustThemes.find(row => row.theme === theme);
  if (!labels) return settings;

  const escalation = (row: Dtos["ComposerEscalation"]) => labels.escalations.find(label => label.policy === row.policy) ?? row;
  const mode = (row: Dtos["ComposerTrust"]) => ({ ...row, ...labels.modes.find(label => label.mode === row.mode), theme: labels.theme,
    escalation: row.escalation ? escalation(row.escalation) : null });

  return { ...settings, trust: mode(settings.trust), trust_choices: settings.trust_choices ? {
    modes: settings.trust_choices.modes.map(mode), escalations: settings.trust_choices.escalations.map(escalation),
  } : null };
}

import { get, writable } from "svelte/store";
import type { Dtos } from "../src/index.ts";

const storageKey = "atman.ui.prompt-suggestion";

let hostSync: ((enabled: boolean) => void) | undefined;

export const promptSuggestionsEnabled = writable(true, (set) => {
  try {
    set(localStorage.getItem(storageKey) !== "off");
  } catch {
    /* Use this window's default preference. */
  }
  const sync = (event: StorageEvent) => {
    if (event.key === storageKey || event.key === null) {
      set(event.newValue !== "off");
    }
  };
  window.addEventListener("storage", sync);
  return () => window.removeEventListener("storage", sync);
});

export function setPromptSuggestionHostSync(callback: ((enabled: boolean) => void) | undefined): void {
  hostSync = callback;
}

export function syncPromptSuggestionFromHost(enabled: boolean): void {
  promptSuggestionsEnabled.set(enabled);
  try {
    localStorage.setItem(storageKey, enabled ? "on" : "off");
  } catch {
    /* Storage is optional. */
  }
}

export function setPromptSuggestionDisplay(enabled: boolean): void {
  syncPromptSuggestionFromHost(enabled);
  hostSync?.(enabled);
}

export function hasCompletedExchange(items: readonly Dtos["ConversationItem"][]): boolean {
  let sawUser = false;
  for (const item of items) {
    if (item.body.kind !== "message") continue;
    if (item.body.role === "user") {
      sawUser = true;
    } else if (sawUser && item.body.role === "assistant") {
      const hasText = item.body.parts.some((part) => part.kind === "text" && part.text.trim().length > 0);
      if (hasText) return true;
    }
  }
  return false;
}

export type PromptSuggestionEligibilityInput = Readonly<{
  enabled: boolean;
  hasConsole: boolean;
  aborted: boolean;
  verified: boolean;
  active: boolean;
  composerSettled: boolean;
  address: Dtos["FlowAddress"];
  page: Dtos["ConversationPage"] | undefined;
  items: readonly Dtos["ConversationItem"][];
  draftBusy: boolean;
  draftPending: boolean;
  draftText: string;
  hasAttachments: boolean;
  hasLiveDraft: boolean;
  inboxTotal: number;
  hasApprovalAttention: boolean;
  execution: Dtos["FlowExecutionResponse"] | undefined;
  requireExecution?: boolean;
  goal: Dtos["OverviewGoal"] | null | undefined;
  hasOpenInteraction: boolean;
}>;

export function evaluatePromptSuggestionKey(input: PromptSuggestionEligibilityInput): string | undefined {
  if (!input.enabled || !input.hasConsole || input.aborted || !input.verified || !input.page) return undefined;
  if (!input.active || !input.composerSettled) return undefined;
  if (input.draftBusy || input.draftPending || input.draftText !== "" || input.hasAttachments) return undefined;
  if (input.hasLiveDraft) return undefined;
  if (input.inboxTotal > 0) return undefined;
  if (input.hasApprovalAttention) return undefined;
  if (input.requireExecution) {
    if (input.execution?.phase !== "idle") return undefined;
  } else if (input.execution && input.execution.phase !== "idle") {
    return undefined;
  }
  if (input.goal?.status === "active") return undefined;
  if (input.hasOpenInteraction) return undefined;
  if (!hasCompletedExchange(input.items)) return undefined;
  return `${input.address.session_id}/${input.address.instance_id}/${input.page.head.branch}/${input.page.head.version}/${input.page.source.cursor.sequence}/${input.page.source.cursor.digest}`;
}

export type PromptSuggestionController = Readonly<{
  sync: (key: string | undefined, request: (signal: AbortSignal) => Promise<string | null | undefined>) => void;
  visible: (key: string | undefined) => string | undefined;
  dismiss: (key: string | undefined) => boolean;
  dispose: () => void;
}>;

export function createPromptSuggestionController(onChange: () => void, debounceMs = 120): PromptSuggestionController {
  let cachedKey: string | undefined;
  let cachedText: string | undefined;
  let dismissedKey: string | undefined;
  let pendingKey: string | undefined;
  let pendingAbort: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;

  const cancelPending = () => {
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
    pendingAbort?.abort();
    pendingAbort = undefined;
    pendingKey = undefined;
  };

  let subscribed = false;
  const unsubscribe = promptSuggestionsEnabled.subscribe((enabled) => {
    if (!subscribed) {
      subscribed = true;
      return;
    }
    if (!enabled) {
      cancelPending();
    } else if (cachedText === undefined) {
      cachedKey = undefined;
    }
    if (!disposed) onChange();
  });

  const isVisibleDocument = () => typeof document === "undefined" || document.visibilityState !== "hidden";

  return {
    sync(key, request) {
      if (disposed || !key || !get(promptSuggestionsEnabled) || !isVisibleDocument()) {
        cancelPending();
        return;
      }
      if (key === dismissedKey || key === cachedKey) {
        if (pendingKey !== undefined && pendingKey !== key) cancelPending();
        return;
      }
      if (key === pendingKey) return;
      cancelPending();
      pendingKey = key;
      const controller = new AbortController();
      pendingAbort = controller;
      const run = async () => {
        timer = undefined;
        if (disposed || controller.signal.aborted || pendingKey !== key) return;
        try {
          const suggestion = await request(controller.signal);
          if (disposed || controller.signal.aborted || pendingKey !== key) return;
          pendingAbort = undefined;
          pendingKey = undefined;
          cachedKey = key;
          const cleaned = suggestion?.trim();
          cachedText = cleaned ? cleaned : undefined;
          onChange();
        } catch {
          if (pendingAbort === controller) {
            pendingAbort = undefined;
            pendingKey = undefined;
          }
        }
      };
      if (debounceMs > 0) {
        timer = setTimeout(() => { void run(); }, debounceMs);
      } else {
        void run();
      }
    },

    visible(key) {
      if (disposed || !key || !get(promptSuggestionsEnabled) || !isVisibleDocument()) return undefined;
      if (key !== cachedKey || key === dismissedKey) return undefined;
      return cachedText;
    },

    dismiss(key) {
      if (disposed || !key || key !== cachedKey || key === dismissedKey || !cachedText) return false;
      dismissedKey = key;
      cancelPending();
      onChange();
      return true;
    },

    dispose() {
      disposed = true;
      cancelPending();
      unsubscribe();
    },
  };
}

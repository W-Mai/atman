import { flushSync, mount, tick, unmount } from "svelte";
import type { ApprovalView } from "./approval-activity.ts";
import type { ActivityView } from "./execution-activity.ts";
import ConsoleComposer from "./ConsoleComposer.svelte";
import type { ConsoleSnapshot, ConversationConsole } from "./conversation.ts";

const idle: ConsoleSnapshot = {
  text: "", feedback: "", editable: false, canSend: false, canCheck: false,
  canRetry: false, hasPending: false, hasEarlierView: false,
};

type Publication = { snapshot: ConsoleSnapshot; actions: ConversationConsole };

export function sharedConsole(target: HTMLElement, openApprovals: (view: ApprovalView, trigger: HTMLButtonElement) => void) {
  let active: object | undefined;
  let bindingIdentity = 0;
  let current: Publication | undefined;
  const publications = new WeakMap<object, Publication>();
  const node = mount(ConsoleComposer, {
    target,
    props: {
      openApprovals,
      inbox: (identity, action) => { if (identity === bindingIdentity) current?.actions.inbox(action); },
      history: () => current?.actions.inputHistory() ?? [],
      completePaths: async (prefix, signal) => current?.actions.completePaths?.(prefix, signal),
      completeFlows: async (prefix, signal) => current?.actions.completeCommands?.(prefix, signal) ?? [],
      edit: (value) => current?.actions.edit(value),
      send: () => current?.actions.send(),
      checkDelivery: () => current?.actions.checkDelivery(),
      retry: () => current?.actions.retry(),
      jumpLatest: () => current?.actions.jumpLatest(),
      addImages: (identity, images) => identity === bindingIdentity ? current?.actions.addImages(images) : undefined,
      removeAttachment: (attachment) => current?.actions.removeAttachment(attachment),
      editQuote: (identity, original, text) => identity === bindingIdentity && current
        ? current.actions.editQuote(original, text) : "The conversation changed. Reopen the quote to edit.",
      browseModels: async (query, signal) => current?.actions.browseModels(query, signal),
      editPreference: (identity, revision, value) => {
        if (identity === bindingIdentity) return current?.actions.editPreference(revision, value);
      },
      checkPreference: (identity) => { if (identity === bindingIdentity) current?.actions.checkPreference(); },
      retryPreference: (identity) => { if (identity === bindingIdentity) current?.actions.retryPreference(); },
      discardPreference: (identity) => { if (identity === bindingIdentity) current?.actions.discardPreference(); },
      showHistory: (trigger) => current?.actions.showHistory?.(trigger),
      askQuestion: (trigger) => current?.actions.askQuestion?.(trigger),
      dismissGhostPrompt: () => current?.actions.dismissGhostPrompt?.(),
    },
  });

  const lifetime = new AbortController();
  const editor = () => target.querySelector<HTMLTextAreaElement>("textarea[data-binding]");
  const selections = new WeakMap<object, { text: string; start: number; end: number; direction: HTMLTextAreaElement["selectionDirection"] }>();
  let resumePane: HTMLElement | undefined;

  function resume(): void {
    const pane = resumePane;
    if (!pane || document.activeElement !== pane) { resumePane = undefined; return; }
    if (current?.actions.pane !== pane || !current.snapshot.editable || target.closest("[inert], [hidden]")) return;
    void tick().then(() => {
      if (resumePane !== pane || current?.actions.pane !== pane || !current.snapshot.editable || document.activeElement !== pane) return;
      resumePane = undefined;
      if (!target.closest("[inert], [hidden]")) editor()?.focus({ preventScroll: true });
    });
  }

  function install(publication: Publication | undefined, force = false): void {
    const rebound = force || current?.actions !== publication?.actions;
    if (rebound) {
      const field = editor();
      if (field && current?.snapshot.editable) selections.set(current.actions.draftIdentity, {
        text: field.value, start: field.selectionStart, end: field.selectionEnd, direction: field.selectionDirection,
      });
      current?.actions.pane.removeAttribute("data-active-pane");
      publication?.actions.pane.setAttribute("data-active-pane", "");
      bindingIdentity++;
    }
    current = publication;
    const update = () => node.update(publication?.snapshot ?? idle, bindingIdentity, publication?.actions.draftIdentity);
    if (rebound) {
      flushSync(update);
      const field = editor();
      const saved = publication && selections.get(publication.actions.draftIdentity);
      if (field && saved && saved.text === field.value) field.setSelectionRange(saved.start, saved.end, saved.direction);
    } else update();
    if (resumePane) resume();
  }

  target.parentElement?.addEventListener("atman-quote-selection", event => {
    const value = (event as CustomEvent<unknown>).detail;
    if (current?.snapshot.editable && !current.snapshot.hasPending && typeof value === "string" &&
        event.target instanceof Element && current.actions.pane.contains(event.target) && !document.querySelector("dialog[open]"))
      node.quoteSelection(value);
  }, { signal: lifetime.signal });

  target.parentElement?.addEventListener("focusout", (event) => {
    if (event.target === resumePane) resumePane = undefined;
  }, { signal: lifetime.signal });

  target.parentElement?.addEventListener("keydown", (event) => {
    if (!current || event.defaultPrevented || event.isComposing || event.keyCode === 229 || event.shiftKey || event.metaKey) return;
    const { pane, releaseReadingAnchor, toggleLatestWork, jumpLatest } = current.actions;
    if (target.closest("[inert]") || !(event.target instanceof HTMLElement) || event.target.closest("[inert], dialog") ||
        (event.target !== pane && event.target !== editor()) || pane.closest("[inert], [hidden]") || pane.clientHeight === 0) return;
    if (event.altKey && !event.ctrlKey && (event.code === "KeyO" || event.key.toLowerCase() === "o")) {
      event.preventDefault();
      if (!event.repeat) toggleLatestWork();
    } else if (event.ctrlKey && !event.altKey && event.key.toLowerCase() === "o") {
      event.preventDefault();
      if (!event.repeat) current.actions.toggleLatestTool();
    } else if (event.key === "End" && event.ctrlKey && !event.altKey) {
      event.preventDefault();
      jumpLatest();
    } else if (!event.ctrlKey && !event.altKey && (event.key === "PageUp" || event.key === "PageDown")) {
      event.preventDefault();
      const up = event.key === "PageUp";
      releaseReadingAnchor(up);
      const style = getComputedStyle(pane.querySelector(".entry") ?? pane);
      const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.5;
      const step = Math.max(10 * line, Math.floor(pane.clientHeight * 0.85));
      pane.scrollBy({ top: up ? -step : step, behavior: "instant" });
    }
  }, { signal: lifetime.signal });

  return {
    resumeFrom(pane: HTMLElement): void {
      if (matchMedia("(pointer: coarse)").matches || document.activeElement !== pane) return;
      resumePane = pane;
      resume();
    },
    activate(owner?: object): void {
      if (active === owner) return;
      active = owner;
      node.updateApprovals(undefined);
      target.hidden = owner === undefined;
      install(owner === undefined ? undefined : publications.get(owner), true);
    },
    presentApprovals(view: ApprovalView | undefined): void {
      node.updateApprovals(view);
    },
    presentActivity(view: ActivityView | undefined): void {
      node.updateActivity(view);
    },
    publish(owner: object, snapshot: ConsoleSnapshot, actions: ConversationConsole): void {
      const publication = { snapshot, actions };
      publications.set(owner, publication);
      if (active === owner) install(publication);
    },
    sendCurrent(): void {
      current?.actions.send();
    },
    destroy(): void {
      current?.actions.pane.removeAttribute("data-active-pane");
      lifetime.abort();
      resumePane = undefined;
      current = undefined;
      active = undefined;
      void unmount(node);
    },
  };
}

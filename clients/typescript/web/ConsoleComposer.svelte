<script lang="ts">
  import { selectTrustTheme, trustAppearance, withTrustTheme } from "./trust-appearance.ts";
  import ReasoningMeter from "./ReasoningMeter.svelte";
  import { PastedDraft } from "./pasted-draft.ts";
  import { quiet } from "./approval-focus.ts";
  import { workspaceBrowseError } from "./project-directory.ts";
  import { collectCommands, nativeCommands, usable } from "./command-menu.ts";
  import { flushSync, onDestroy, tick } from "svelte";
  import type { ApprovalView } from "./approval-activity.ts";
  import type { ActivityView } from "./execution-activity.ts";
  import type { Dtos } from "../src/index.ts";
  import InboxQueue from "./InboxQueue.svelte";
  import type { InboxAction } from "./inbox.ts";
  import ComposerSettings from "./ComposerSettings.svelte";
  import { clipboardImages, droppedImages, formatBytes, imageByteSize, imageDataUrl, imageMimeTypes, readComposerImages } from "./composer-images.ts";
  import ImageZoom from "./ImageZoom.svelte";
  import { projectReasoning, reasoningLabel, type ConsoleSettings } from "./composer-settings.ts";
  import type { ConsoleSnapshot } from "./conversation.ts";

  let { history, completeFlows, completePaths, openApprovals, inbox, edit, send, checkDelivery, retry, jumpLatest, showHistory, askQuestion, addImages, removeAttachment, editQuote, browseModels,
    editPreference, checkPreference, retryPreference, discardPreference, dismissGhostPrompt }: {
    openApprovals: (view: ApprovalView, trigger: HTMLButtonElement) => void;
    inbox: (identity: number, action: InboxAction) => void;
    history: () => string[];
    completePaths: (prefix: string, signal: AbortSignal) => Promise<Dtos["ImagePathCompletions"] | undefined>;
    completeFlows: (prefix: string, signal: AbortSignal) => Promise<readonly Dtos["InstalledCommand"][]>;
    edit: (value: string) => void;
    send: () => void;
    checkDelivery: () => void;
    retry: () => void;
    jumpLatest: () => void;
    showHistory: (trigger: HTMLButtonElement) => void;
    askQuestion: (trigger: HTMLButtonElement) => void;
    addImages: (identity: number, images: readonly Dtos["InlineImage"][]) => string | undefined;
    removeAttachment: (attachment: Dtos["InlineImage"] | "quote") => void;
    editQuote: (identity: number, original: string | undefined, text: string) => string | undefined;
    browseModels: (query: string, signal: AbortSignal) => Promise<ConsoleSettings | undefined>;
    editPreference: (identity: number, revision: string, value: Dtos["ComposerPreferenceEdit"]) => string | undefined;
    checkPreference: (identity: number) => void;
    retryPreference: (identity: number) => void;
    discardPreference: (identity: number) => void;
    dismissGhostPrompt?: () => void;
  } = $props();

  let view: ConsoleSnapshot = $state.raw({
    text: "",
    feedback: "",
    canSend: false,
    canCheck: false,
    canRetry: false,
    editable: false,
    hasPending: false,
    hasEarlierView: false,
  });
  let approvals = $state.raw<ApprovalView>();
  // The review block sits above the composer by itself; the chip stays for what it does not show (a hidden review, more queued requests).
  let pendingApprovals = $derived(!approvals?.attention ? 0
    : Math.max(0, (approvals.snapshot?.requests.length ?? 0) - (approvals.review?.requests.length ?? 0)));

  export function updateApprovals(next: ApprovalView | undefined): void {
    approvals = next;
  }

  // The model is working: the frame goes quiet (render/composer.rs:389-415, streaming border: subtle_fg, 0.35 s fade). The terminal has
  // no stop button: Esc cancels the turn (key_handler.rs:1448-1458) and Ctrl+C stops it (:1518-1537). The web keeps Esc and adds one
  // quiet ■ in the border, styled like its neighbours (⑂ ? ❝ +), as a pointer and screen-reader route to the same cancel.
  let working = $state(false);
  export function updateActivity(next: ActivityView | undefined): void {
    working = !!next?.attention && (["running", "finishing", "cancelling"] as readonly string[]).includes(next.observed?.phase ?? "");
  }
  const stopTurn = (event: Event) => (event.currentTarget as HTMLElement).dispatchEvent(
    new CustomEvent("atman-command", { detail: { id: "cancel" }, bubbles: true, cancelable: true }));

  let editor = $state<HTMLTextAreaElement>();
  let filePicker = $state<HTMLInputElement>();
  let readingImages = $state(false);
  // The picker, the paste and the drop all end in `attach`, so there is one list of images and one set of limits.
  let dragging = $state(false);
  let zoom = $state.raw<Dtos["InlineImage"]>();
  let zoomOpener: HTMLElement | undefined;
  const canAttachImages = $derived(!view.deviceInput || !!view.deviceImageInput);
  let imageFeedback = $state("");
  let showPendingDelivery = $state(false);
  let pendingTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    clearTimeout(pendingTimer);
    pendingTimer = undefined;
    const isQuietSend = view.hasPending && !view.canRetry && (!view.feedback || view.feedback === "Sending…");
    if (!view.hasPending || !isQuietSend) {
      showPendingDelivery = view.hasPending;
      return;
    }
    showPendingDelivery = false;
    pendingTimer = setTimeout(() => {
      showPendingDelivery = true;
    }, 250);
    return () => {
      clearTimeout(pendingTimer);
      pendingTimer = undefined;
    };
  });
  $effect(() => {
    void displayed;
    const field = editor;
    if (!field || (typeof CSS !== "undefined" && CSS.supports?.("field-sizing", "content"))) return;
    const scroller = field.closest<HTMLElement>(".workspace")?.querySelector<HTMLElement>(".content");
    const savedScroll = scroller?.scrollTop;
    field.style.height = "auto";
    field.style.height = `${field.scrollHeight}px`;
    if (scroller && savedScroll !== undefined) scroller.scrollTop = savedScroll;
  });
  $effect(() => {
    const workspace = editor?.closest<HTMLElement>(".workspace");
    if (!workspace) return;
    const onWorkspaceDragOver = (event: DragEvent) => {
      if (document.querySelector("dialog[open]:not(.panel-window)")) return;
      if (event.target instanceof Element && event.target.closest(".input-console, .attachment-strip")) return;
      dragOver(event);
    };
    const onWorkspaceDrop = (event: DragEvent) => {
      if (document.querySelector("dialog[open]:not(.panel-window)")) return;
      if (event.target instanceof Element && event.target.closest(".input-console, .attachment-strip")) return;
      drop(event);
    };
    workspace.addEventListener("dragover", onWorkspaceDragOver);
    workspace.addEventListener("dragleave", dragLeave);
    workspace.addEventListener("drop", onWorkspaceDrop);
    return () => {
      workspace.removeEventListener("dragover", onWorkspaceDragOver);
      workspace.removeEventListener("dragleave", dragLeave);
      workspace.removeEventListener("drop", onWorkspaceDrop);
    };
  });
  let composing = $state(false);
  type Completion = { token: string; label: string; insert?: string; control?: HTMLButtonElement };
  let completions = $state.raw<Completion[]>([]);
  let completionIndex = $state(0);
  const interjections = ["!nudge", "!course-correct", "!redirect", "!stop"] as const;
  const prefillKeys: Readonly<Record<string, string>> = {g: interjections[0], b: interjections[1], r: interjections[2]};
  const completionId = $props.id();
  let lookup: AbortController | undefined;
  let completedPrefix: string | undefined;
  let lookupNotice = $state("");
  let lookupTimer: ReturnType<typeof setTimeout> | undefined;

  function closeCompletions() {
    clearTimeout(lookupTimer);
    lookup?.abort();
    lookup = undefined;
    completedPrefix = undefined;
    lookupNotice = "";
    completions = [];
    completionIndex = 0;
  }
  onDestroy(closeCompletions);

  function remoteCompletion(text: string) {
    if (view.canCompleteCommands && /^\/[^\s/\p{Cc}]*$/u.test(text) && new TextEncoder().encode(text).length <= 256) return "flow";
    if (view.canCompletePaths && text.startsWith("@") && !text.startsWith('@"') && !/[\p{Cc}]|\s$/u.test(text) &&
        new TextEncoder().encode(text).length <= 4097) return "path";
  }

  function completeCommand() {
    const shell = editor?.closest<HTMLElement>(".shell");
    const prefix = draft.text;
    closeCompletions();
    if (!shell || composing || !view.editable || prefix !== draft.shown || prefix.includes("\n")) return;
    if (prefix.startsWith(":")) {
      completions = collectCommands(shell)
        .map(row => ({token: ":" + row.id, label: row.label, control: row.control}))
        .filter(row => row.token.startsWith(prefix.toLowerCase()))
        .sort((a, b) => Number(b.token === prefix.toLowerCase()) - Number(a.token === prefix.toLowerCase()));
      return;
    }
    if (view.canPrefillInterjections && prefix.startsWith("!")) {
      completedPrefix = prefix;
      completions = interjections.filter(token => token.startsWith(prefix.toLowerCase()) && (token !== "!nudge" || view.canNudge)
        && (token !== "!course-correct" || view.canCourseCorrect) && (token !== "!redirect" || view.canRedirect))
        .map(token => ({token, label: token === "!nudge" ? "Insert at the next model boundary" :
          token === "!course-correct" ? "Restart the active model request with a correction" :
            token === "!redirect" ? "Switch the active turn to another Flow entry" : "Stop the focused turn"}));
      return;
    }
    const kind = remoteCompletion(prefix);
    if (!kind) return;
    const request = lookup = new AbortController();
    const currentQuery = () => !request.signal.aborted && prefix === draft.text && editor === document.activeElement;
    lookupTimer = setTimeout(async () => {
      const query = prefix.slice(1);
      try {
        if (kind === "flow") {
          const rows = await completeFlows(query, request.signal);
          if (currentQuery()) completions = rows.map(row => ({token: "/" + row.name, label: row.project ? "Project Flow" : "User Flow"}));
        } else {
          const result = await completePaths(query, request.signal);
          if (!result || !currentQuery()) return;
          if (result.unavailable) lookupNotice = workspaceBrowseError[result.unavailable];
          const normalized = query.replaceAll("\\", "/");
          const parent = normalized.slice(0, normalized.lastIndexOf("/") + 1);
          const base = /^(\.\.?\/|\/|[a-z]:\/)/i.test(parent) ? parent : "./" + parent;
          completions = result.entries.map(({name, directory}) => {
            const path = base + name;
            const token = "@" + path + (directory ? "/" : "");
            if (directory) return {token, label: "dir", insert: token};
            const image = /\.(png|jpe?g|gif|webp)$/i.test(name);
            // A bare absolute path at the start of a draft would be parsed as a slash command.
            const quoted = /\s/u.test(path) || (!image && path.startsWith("/")) ? JSON.stringify(path) : path;
            return {token, label: image ? "image" : "file", insert: (image ? "@" : "") + quoted + " "};
          });
        }
      } catch {
        if (kind === "path" && currentQuery()) lookupNotice = "Couldn’t read this folder.";
      } finally {
        if (lookup === request) { lookup = undefined; completedPrefix = prefix; }
      }
    }, 75);
  }

  function acceptCommand(row: Completion) {
    const shell = editor?.closest<HTMLElement>(".shell");
    const matches = row.control ? !!shell && usable(shell, row.control) && row.token.startsWith(draft.text.toLowerCase()) : completedPrefix === draft.text;
    if (!matches || !completions.includes(row)) {
      completeCommand();
      return;
    }
    replaceText(row.insert ?? row.token + " ", 0, draft.shown.length);
    editor?.focus({preventScroll: true});
  }
  let recalled: { entries: string[]; index: number; original: PastedDraft } | undefined;
  const pastes = new WeakMap<object, PastedDraft>();
  let draft = new PastedDraft();
  let displayed = $state("");
  let lastFold = $state<number>();
  let visibleGhost = $derived(
    view.editable && !displayed && !composing && !view.attachments && !completions.length && !view.hasPending
      ? (view.ghostPrompt || undefined)
      : undefined
  );
  function acceptGhostPrompt(): void {
    if (!editor || !visibleGhost) return;
    replaceText(visibleGhost, 0, 0);
    editor.focus({ preventScroll: true });
  }
  let identityKey: object | undefined;
  let beforeEdit: readonly [number, number] | undefined;
  let quoteExpanded = $state(false);
  let quotePreview = $state<HTMLQuoteElement>();
  let queue = $state<InboxQueue>();
  let directEdit = $state<string | null>();
  let returnToEditor = false;
  let model = $derived(view.settings?.model);
  let settings = $derived(withTrustTheme(view.settings, $trustAppearance));
  let trust = $derived(settings?.trust);
  let escalation = $derived(trust?.mode === "eager" ? trust.escalation : undefined);
  let meterControl = $state<ReasoningMeter>();
  let meter = $derived(model?.status === "ready" ? projectReasoning(model.reasoning) : undefined);

  let binding = $state(0);
  let settingsOpen = $state(false);
  type Section = "model" | "reasoning" | "trust_mode" | "escalation" | "theme";
  let settingsSection = $state<Section>("model");
  let browseTrigger: HTMLButtonElement | undefined;
  let quoteDialog = $state<HTMLDialogElement>();
  let quoteEdit = $state<{ binding: number; original: string | undefined; text: string; error: string }>();

  function openSettings(event: MouseEvent & { currentTarget: HTMLButtonElement }, section: Section = "model"): void {
    if (!current(event)) return;
    returnToEditor = !matchMedia("(pointer: coarse)").matches || returnToEditor;
    browseTrigger = event.currentTarget;
    settingsSection = section;
    settingsOpen = true;
  }

  function closeSettings(): void {
    settingsOpen = false;
    const trigger = browseTrigger;
    browseTrigger = undefined;
    if (trigger?.isConnected) (returnToEditor && view.editable ? editor : trigger)?.focus({ preventScroll: true });
    returnToEditor = false;
  }

  function providerCommand(): HTMLButtonElement | undefined {
    const shell = editor?.closest<HTMLElement>(".shell");
    if (!shell) return undefined;
    return collectCommands(shell).find((command) => command.id === "providers")?.control;
  }

  export function update(next: ConsoleSnapshot, identity: number, owner?: object): void {
    if (binding === identity && view.inbox && !next.inbox && queue?.ownsFocus()) editor?.focus({preventScroll: true});
    if (binding !== identity) {
      beforeEdit = undefined;
      closeCompletions();
      identityKey = owner;
      draft = (owner && pastes.get(owner)) ?? new PastedDraft();
      if (owner) pastes.set(owner, draft);
      composing = false;
      recalled = undefined;
      quoteExpanded = false;
      readingImages = false;
      imageFeedback = "";
      directEdit = undefined;
      returnToEditor = false;
      settingsOpen = false;
      browseTrigger = undefined;
      quoteDialog?.close();
      quoteEdit = undefined;
    }
    binding = identity;
    if (next.attachments?.quote !== view.attachments?.quote) quoteExpanded = false;
    if (!next.editable || next.text !== draft.text || (view.canPrefillInterjections && !next.canPrefillInterjections) ||
      (view.canNudge && !next.canNudge) || (view.canCourseCorrect && !next.canCourseCorrect) || (view.canRedirect && !next.canRedirect) || (view.canCompleteCommands && !next.canCompleteCommands) ||
      (view.canCompletePaths && !next.canCompletePaths)) closeCompletions();
    draft.sync(next.text);
    displayed = draft.shown;
    lastFold = draft.lastFold;
    view = next;
  }

  function current(event: Event): boolean {
    return (event.currentTarget as HTMLElement).dataset.binding === String(binding);
  }

  function onKeydown(event: KeyboardEvent): void {
    if (!current(event) || event.isComposing || composing || event.keyCode === 229) return;
    if (!editor || !view.editable) return;
    if ((event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && event.key === "Enter") {
      event.preventDefault();
      if (!event.repeat) submitDraft();
      return;
    }
    if (event.metaKey) return;
    const key = event.key.toLowerCase();
    if (view.canPrefillInterjections && (key !== "g" || view.canNudge) && (key !== "b" || view.canCourseCorrect) && (key !== "r" || view.canRedirect) && event.ctrlKey && !event.altKey && !event.shiftKey && prefillKeys[key]) {
      event.preventDefault();
      const prefix = prefillKeys[key] + " ";
      if (event.repeat || draft.text.startsWith(prefix)) return;
      const {selectionStart, selectionEnd, selectionDirection} = editor;
      replaceText(prefix, 0, 0);
      editor.setSelectionRange(selectionStart + prefix.length, selectionEnd + prefix.length, selectionDirection);
      return;
    }
    if (key === "tab" && event.shiftKey && !event.ctrlKey && !event.altKey && queue?.focusRows()) {
      event.preventDefault();
      closeCompletions();
      return;
    }
    if (quotePreview && !event.ctrlKey && !event.altKey && !event.shiftKey && (key === "pageup" || key === "pagedown")) {
      event.preventDefault();
      const line = parseFloat(getComputedStyle(quotePreview).lineHeight) || 16;
      quotePreview.scrollBy({ top: (key === "pageup" ? -4 : 4) * line, behavior: "instant" });
      return;
    }
    if (completions.length && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      if (["arrowup", "arrowdown", "escape", "tab", "enter"].includes(key)) {
        event.preventDefault();
        if (key === "escape") closeCompletions();
        else if (key === "tab" || key === "enter") {
          if (!event.repeat) acceptCommand(completions[completionIndex]!);
        } else {
          completionIndex = (completionIndex + (key === "arrowup" ? -1 : 1) + completions.length) % completions.length;
          void tick().then(() => document.getElementById(completionId + "-" + completionIndex)?.scrollIntoView({block: "nearest"}));
        }
        return;
      }
    }
    if (!event.shiftKey && ((event.ctrlKey && !event.altKey && ["a","e","h","w"].includes(key)) ||
        (event.altKey && !event.ctrlKey && key === "backspace"))) {
      event.preventDefault();
      if (key === "a" || key === "e") {
        const pos = key === "a" ? 0 : editor.value.length;
        editor.setSelectionRange(pos, pos);
      } else {
        const end = editor.selectionEnd;
        let start = editor.selectionStart;
        if (start === end && start > 0) {
          const prefix = editor.value.slice(0, end);
          const suffix = key === "h" ? /[\s\S]$/u : /[^ \t\n\r\f\v]*[ \t\n\r\f\v]*$/;
          start -= prefix.match(suffix)?.[0].length ?? 0;
        }
        replaceText("", start, end);
      }
      return;
    }
    if (event.altKey) return;
    if (!event.ctrlKey && !event.shiftKey && key === "arrowright" && visibleGhost &&
        editor.value === "" && editor.selectionStart === 0 && editor.selectionEnd === 0) {
      event.preventDefault();
      if (!event.repeat) acceptGhostPrompt();
      return;
    }
    if (!event.ctrlKey && !event.shiftKey && key === "escape" && visibleGhost) {
      event.preventDefault();
      dismissGhostPrompt?.();
      return;
    }
    if (!event.ctrlKey && !event.shiftKey && key === "f4" && view.attachments?.quote) {
      event.preventDefault();
      if (!event.repeat) quoteExpanded = !quoteExpanded;
      return;
    }
    if (event.ctrlKey && !event.shiftKey && key === "u" && !view.hasPending) {
      const attachment = view.attachments?.quote !== undefined ? "quote" : view.attachments?.images?.at(-1);
      if (attachment) { event.preventDefault(); if (!event.repeat) removeAttachment(attachment); return; }
    }
    if (event.ctrlKey && !event.shiftKey && key === "t" && model?.status === "ready") {
      const revision = view.settings?.edit_revisions?.reasoning;
      const { choices, requested } = model.reasoning;
      if (revision && model.reasoning.available && choices.length && view.preference) {
        event.preventDefault();
        if (!event.repeat && !view.preference.busy && !view.preference.unsettled) {
          const index = Math.max(0, choices.findIndex(choice => requested ? reasoningLabel(choice) === reasoningLabel(requested) : choice.type === "provider_default"));
          const next = choices[(index + 1) % choices.length];
          meterControl?.showFeedback();
          directEdit = editPreference(binding, revision, { field: "reasoning", value: next && next.type !== "provider_default"
            ? {kind: "selection", selection: next} : {kind: "model_default"} }) ?? null;
        }
      }
      return;
    }
    if (!event.ctrlKey && !event.shiftKey && (key === "arrowup" || key === "arrowdown") &&
        editor.selectionStart === editor.selectionEnd && (recalled || (key === "arrowup" && editor.selectionStart === 0))) {
      if (!recalled) { const entries = history(); if (!entries.length) return; recalled = {entries, index: entries.length, original: draft}; }
      event.preventDefault();
      const next = Math.max(0, Math.min(recalled.entries.length, recalled.index + (key === "arrowup" ? -1 : 1)));
      recalled.index = next;
      draft = next === recalled.entries.length ? recalled.original : new PastedDraft();
      if (next === recalled.entries.length) recalled = undefined;
      else draft.sync(recalled.entries[next]!);
      if (identityKey) pastes.set(identityKey, draft);
      publishDraft(draft.shown.length);
      return;
    }
    if (key === "tab" && !event.ctrlKey && !event.shiftKey && expandPaste()) {
      event.preventDefault();
      return;
    }
    if (key === "escape" && (lookup || lookupNotice)) { event.preventDefault(); closeCompletions(); return; }
    if (key === "tab" && !event.ctrlKey && !event.shiftKey && (/^:[^\n]*$/.test(editor.value) ||
        (view.canPrefillInterjections && /^![^\s]*$/.test(editor.value)) || remoteCompletion(editor.value))) {
      if (lookup) { event.preventDefault(); return; }
      if (completedPrefix === editor.value) return;
      completeCommand();
      if (completions.length || lookup) event.preventDefault();
      return;
    }
    if (event.ctrlKey && !event.metaKey && !event.altKey && event.key.toLowerCase() === "j") {
      event.preventDefault();
      insertText("\n");
      return;
    }
    if (event.key !== "Enter" || event.shiftKey) return;
    event.preventDefault();
    if (!event.repeat) submitDraft();
  }

  function submitDraft(): void {
    if (!editor || readingImages) return;
    const text = draft.text;
    const stop = view.canPrefillInterjections && text.trim().toLowerCase() === "!stop";
    const id = stop ? "cancel" : text.trim().slice(1);
    if (stop || (text.startsWith(":") && nativeCommands.has(id))) {
      const identity = binding;
      const handled = !editor.dispatchEvent(new CustomEvent("atman-command", {bubbles:true,cancelable:true,detail:{id}}));
      if (handled && identity === binding && view.text === text) edit("");
      if (identity === binding) imageFeedback = handled ? "" : "Command unavailable in this view.";
      return;
    }
    if (view.canSend) { recalled = undefined; send(); }
  }

  function insertText(text: string): void {
    if (!editor || !view.editable) return;
    replaceText(text, editor.selectionStart, editor.selectionEnd);
    editor.focus();
  }

  function publishDraft(caret?: number): void {
    displayed = draft.shown;
    lastFold = draft.lastFold;
    if (editor && caret !== undefined) {
      editor.value = displayed;
      editor.setSelectionRange(caret, caret);
    }
    edit(draft.text);
    completeCommand();
  }

  function replaceText(value: string, start: number, end: number, paste = false): void {
    recalled = undefined;
    beforeEdit = undefined;
    publishDraft(draft.replace(start, end, value, paste));
  }

  function expandPaste(at = editor?.selectionStart): boolean {
    if (!editor || at === undefined) return false;
    const caret = draft.expand(at);
    if (caret === undefined) return false;
    // Disclosure alone must not advance the durable draft's revision.
    displayed = editor.value = draft.shown;
    lastFold = draft.lastFold;
    editor.setSelectionRange(caret, caret);
    return true;
  }

  function copySelection(event: ClipboardEvent, cut: boolean): void {
    if (!current(event) || !editor || !event.clipboardData) return;
    const {selectionStart: start, selectionEnd: end} = editor;
    const text = draft.copy(start, end);
    if (text === undefined) return;
    event.preventDefault();
    event.clipboardData.setData("text/plain", text);
    if (cut && view.editable) replaceText("", start, end);
  }

  function insertNewline(event: Event): void {
    if (current(event)) insertText("\n");
  }

  async function attach(files: File[]): Promise<void> {
    if (!files.length || !view.editable || !canAttachImages) return;
    if (readingImages || view.hasPending) {
      imageFeedback = readingImages ? "Wait for the current image selection." : "Resolve delivery before adding images.";
      return;
    }
    const identity = binding;
    readingImages = true;
    imageFeedback = "";
    const mounted = () => binding === identity && editor?.isConnected === true;
    const stillCurrent = () => mounted() && view.editable && !view.hasPending && canAttachImages;
    try {
      const deviceDraft = view.deviceInput ? { text: view.text, quote: view.attachments?.quote } : undefined;
      const images = await readComposerImages(files, view.attachments?.images ?? [], stillCurrent, deviceDraft);
      if (stillCurrent()) {
        const issue = addImages(identity, images);
        if (issue) imageFeedback = issue;
      }
    } catch (error) {
      if (mounted())
        imageFeedback = error instanceof Error ? error.message : "Could not read images.";
    } finally {
      if (mounted()) readingImages = false;
    }
  }

  function paste(event: ClipboardEvent): void {
    if (!current(event) || !view.editable || !editor || !event.clipboardData) return;
    const files = canAttachImages ? clipboardImages(event.clipboardData) : [];
    const raw = event.clipboardData.getData("text/plain");
    if (!raw && !files.length) return;
    event.preventDefault();
    if (raw) replaceText(raw.replace(/\r\n?/g, "\n"), editor.selectionStart, editor.selectionEnd, true);
    void attach(files);
  }

  const hasFiles = (event: DragEvent) => !!event.dataTransfer && Array.from(event.dataTransfer.types).includes("Files");
  function dragOver(event: DragEvent): void {
    if (!hasFiles(event)) return;
    const isBound = event.currentTarget instanceof HTMLElement && event.currentTarget.dataset.binding !== undefined;
    // A file dropped outside a handler would navigate the tab away from the draft.
    event.preventDefault();
    dragging = (!isBound || current(event)) && view.editable && canAttachImages;
  }
  function dragLeave(event: DragEvent): void {
    if (event.relatedTarget instanceof Node && (event.currentTarget as HTMLElement).contains(event.relatedTarget)) return;
    dragging = false;
  }
  function drop(event: DragEvent): void {
    dragging = false;
    if (!hasFiles(event) || !event.dataTransfer) return;
    const isBound = event.currentTarget instanceof HTMLElement && event.currentTarget.dataset.binding !== undefined;
    event.preventDefault();
    if ((isBound && !current(event)) || !view.editable || !canAttachImages) return;
    const files = droppedImages(event.dataTransfer);
    if (files.length) void attach(files);
    else imageFeedback = "Choose a PNG, JPEG, GIF, or WebP image.";
  }

  function chooseFiles(event: Event & { currentTarget: HTMLInputElement }): void {
    if (!current(event)) return;
    const files = Array.from(event.currentTarget.files ?? []);
    event.currentTarget.value = "";
    void attach(files);
  }

  function remove(event: Event, attachment: Dtos["InlineImage"] | "quote"): void {
    if (!current(event)) return;
    imageFeedback = "";
    removeAttachment(attachment);
    editor?.focus();
  }

  function openQuote(event: Event): void {
    const original = view.attachments?.quote;
    if (!current(event) || !quoteDialog || quoteDialog.open) return;
    flushSync(() => { quoteEdit = { binding, original, text: original ?? "", error: "" }; });
    quoteDialog.showModal();
  }

  export function quoteSelection(value: string) {
    if (!view.editable || view.hasPending || !quoteDialog || quoteDialog.open || !value.trim()) return;
    const original = view.attachments?.quote;
    flushSync(() => { quoteEdit = {binding, original, text: original ? original + "\n\n" + value : value, error: ""}; });
    quoteDialog.showModal();
    quoteDialog.querySelector("textarea")?.focus();
  }

  function saveQuote(event: SubmitEvent): void {
    event.preventDefault();
    if (!quoteEdit) return;
    const error = editQuote(quoteEdit.binding, quoteEdit.original, quoteEdit.text);
    if (error) quoteEdit.error = error;
    else quoteDialog?.close();
  }
</script>

{#key binding}
{#if view.hasEarlierView && !settingsOpen && !completions.length && !lookupNotice}
  <div class="jump-latest-anchor">
    <button type="button" class="console-button latest" data-unread={view.rowsBelow ? "true" : undefined}
      aria-label="Scroll to latest" aria-keyshortcuts="Control+End"
      title="Scroll to latest · Ctrl+End" data-binding={binding}
      onclick={(event) => { if (current(event)) jumpLatest(); }}>↓<span class="latest-word">{view.rowsBelow ? ` ${view.rowsBelow} new` : " latest"}</span></button>
  </div>
{/if}
{#if view.inbox}
  {@const identity = binding}
  <InboxQueue bind:this={queue} returnToDraft={() => editor?.focus({preventScroll: true})} view={view.inbox} dispatch={(action) => inbox(identity, action)} />
{/if}
{#if pendingApprovals && approvals}
  {@const observed = approvals}
  <div class="approval-strip">
    <button type="button" class="console-button approval-link"
      aria-label={`Review pending approvals (${pendingApprovals})`} title="Review pending approvals"
      data-binding={binding} onclick={(event) => { if (current(event)) openApprovals(observed, event.currentTarget); }}>
      <span aria-hidden="true">⚑</span> Approvals <span class="approval-count">{pendingApprovals}</span>
    </button>
  </div>
{/if}
{#if view.attachments || readingImages}
  <div class="attachment-strip" role="group" aria-label="Attachments" data-binding={binding}
    ondragover={dragOver} ondragleave={dragLeave} ondrop={drop}>
    {#if view.attachments?.quote !== undefined}
      <span class="quote-attachment">
        <button type="button" class="console-button attachment" data-command="quote" aria-label="Edit quote" title="Edit quote" aria-haspopup="dialog"
          disabled={!view.editable || view.hasPending} data-binding={binding} onclick={openQuote}>Quote</button>
        <button type="button" class="console-button attachment" aria-label="Remove quote" title="Remove quote"
          disabled={!view.editable || view.hasPending} data-binding={binding} onclick={(event) => remove(event, "quote")}>×</button>
      </span>
      {#if quoteExpanded}<blockquote class="quote-preview" bind:this={quotePreview}>{view.attachments.quote}</blockquote>{/if}
    {/if}
    {#each view.attachments?.images ?? [] as image, index (image)}
      {@const name = image.name ?? "Image"}
      <div class="image-tile">
        <button type="button" class="tile-open" aria-label={"Enlarge " + name} title="Enlarge" aria-haspopup="dialog" data-binding={binding}
          onclick={(event) => { if (current(event)) { zoomOpener = event.currentTarget; zoom = image; } }}>
          <img src={imageDataUrl(image)} alt="" />
          <span class="tile-text"><span class="tile-name">{name}</span><span class="tile-size">[image {index + 1}] · {formatBytes(imageByteSize(image.data_base64))}</span></span>
        </button>
        <button type="button" class="tile-remove" aria-label={"Remove " + name} title={"Remove " + name}
          disabled={!view.editable || view.hasPending} data-binding={binding}
          onclick={(event) => remove(event, image)}>×</button>
      </div>
    {/each}
    {#if readingImages}<span class="attachment-state" role="status">Reading images…</span>{/if}
    {#if view.attachmentsMemoryOnly}<span class="attachment-state" role="status" aria-label="Draft with attachments is only available in this tab" title="Draft with attachments is only available in this tab">tab only</span>{/if}
  </div>
{/if}
{#if zoom}
  <ImageZoom src={imageDataUrl(zoom)} title={zoom.name ?? "Image"} onclose={() => { zoom = undefined; zoomOpener?.focus(); }} />
{/if}
<form class="input-console" data-binding={binding} data-trust={trust?.color} data-working={working || undefined} data-dropping={dragging || undefined}
  ondragover={dragOver} ondragleave={dragLeave} ondrop={drop}
  onpointerdowncapture={() => { returnToEditor = document.activeElement === editor; }} onsubmit={(event) => {
  event.preventDefault();
  if (current(event) && view.canSend && !readingImages) {
    editor?.focus({ preventScroll: true });
    submitDraft();
  }
}}>
  <div class="console-top">
    <div class="input-heading">
      <span class="prompt" aria-hidden="true">&gt;</span>
      {#if view.targetLabel}<span class="console-target" title={view.targetLabel}>{view.targetLabel}</span>{/if}
      {#if lastFold !== undefined}
        <button type="button" class="console-button" title="Expand pasted text (Tab at marker)" aria-label="Expand pasted text"
          onclick={() => { if (!expandPaste()) expandPaste(lastFold); editor?.focus(); }}>↔</button>
      {/if}
    </div>
    <div class="top-controls">
      {#if trust}
        <div class="trust" role="group" aria-label="Permissions">
          <button type="button" class="command-action" tabindex="-1" data-binding={binding} data-command="mode-theme"
            onclick={(event) => openSettings(event, "theme")}>Permission label theme</button>
          {#if view.settings?.edit_revisions}
            <button type="button" class="console-button trust-mode" data-color={trust.color} title={trust.description}
              data-binding={binding} data-command="mode" aria-label="Permissions" aria-haspopup="dialog" onclick={(event) => openSettings(event, "trust_mode")}>{trust.icon} {trust.name}</button>
          {:else}
            <span class="trust-mode" data-color={trust.color} title={trust.description}>{trust.icon} {trust.name}</span>
          {/if}
          {#if escalation}
            <span class="divider" aria-hidden="true">╱</span>
            {#if view.settings?.edit_revisions}
              <button type="button" class="console-button trust-mode" data-color={escalation.color}
                title={"Eager escalation · " + escalation.name} data-binding={binding}
                data-command="escalation" aria-label="Escalation" aria-haspopup="dialog" onclick={(event) => openSettings(event, "escalation")}>{escalation.icon} {escalation.name}</button>
            {:else}
              <span class="trust-mode" data-color={escalation.color}
                title={"Eager escalation · " + escalation.name}>{escalation.icon} {escalation.name}</span>
            {/if}
          {/if}
        </div>
      {/if}
      {#if working}
        <button type="button" class="console-button" data-command="stop" aria-label="Stop current turn" title="Stop current turn · Esc"
          data-binding={binding} onclick={stopTurn}>■</button>
      {/if}
      {#if view.canShowHistory}
        <button type="button" class="console-button" data-command="branches" aria-label="Conversation branches" title="Conversation branches"
          data-binding={binding} onclick={(event) => { if (current(event)) showHistory(event.currentTarget); }}>⑂</button>
      {/if}
      {#if view.canAskQuestion}
        <button type="button" class="console-button" data-command="quickask" aria-label="Quick Ask" title="Quick Ask"
          data-binding={binding} onclick={(event) => { if (current(event)) askQuestion(event.currentTarget); }}>?</button>
      {/if}
      {#if view.attachments?.quote === undefined}
          <button type="button" class="console-button" data-command="quote" aria-label="Add quote" title="Add quote" aria-haspopup="dialog"
            disabled={!view.editable || view.hasPending} data-binding={binding} onclick={openQuote}>❝</button>
      {/if}
      {#if canAttachImages}
        <button type="button" class="console-button" aria-label="Attach images" title="Attach images"
          disabled={!view.editable || view.hasPending || readingImages} data-binding={binding}
          onclick={(event) => { if (current(event)) filePicker?.click(); }}>+</button>
      {/if}
    </div>
  </div>

  {#if canAttachImages}
    {#key binding}
      <input type="file" hidden multiple accept={imageMimeTypes} bind:this={filePicker} data-binding={binding} onchange={chooseFiles} />
    {/key}
  {/if}
  <div class="editor-stack" data-has-ghost={visibleGhost ? "true" : undefined}>
    {#if visibleGhost}
      <div class="ghost-overlay" aria-hidden="true">
        <span class="ghost-text">{visibleGhost}</span><span class="ghost-key">→</span>
      </div>
    {/if}
    <textarea bind:this={editor} data-binding={binding} rows="3" aria-label="Message" placeholder={visibleGhost ? "" : "Message…"} value={displayed}
      readonly={!view.editable} enterkeyhint={view.deviceInput ? "send" : undefined}
      aria-autocomplete="list" aria-haspopup="listbox" aria-controls={completions.length ? completionId : undefined}
      aria-activedescendant={completions.length ? completionId + "-" + completionIndex : undefined}
      onblur={closeCompletions} onfocus={completeCommand}
      onbeforeinput={(event) => { if (current(event)) beforeEdit = [event.currentTarget.selectionStart, event.currentTarget.selectionEnd]; }}
      oninput={(event) => {
        if (current(event)) { quiet.edited(); recalled = undefined; publishDraft(draft.input(event.currentTarget.value, beforeEdit)); beforeEdit = undefined; }
      }}
      oncopy={(event) => copySelection(event, false)} oncut={(event) => copySelection(event, true)}
      oncompositionstart={(event) => { if (current(event)) { composing = true; closeCompletions(); } }}
      oncompositionend={(event) => { if (current(event)) { composing = false; completeCommand(); } }}
      onkeydown={onKeydown} onpaste={paste}></textarea>
    {#if visibleGhost}
      <button type="button" class="ghost-accept-touch" aria-label="Use suggested prompt" title="Use suggested prompt"
        data-binding={binding} onclick={(event) => { if (current(event)) acceptGhostPrompt(); }}>→</button>
    {/if}
  </div>

  {#if completions.length}
    <div class="completion-list" id={completionId} role="listbox" aria-label={displayed.startsWith("@") ? "Path completions" : displayed.startsWith("!") ? "Interjection completions" : "Command completions"}>
      {#each completions as row, index (row.token)}
        <button type="button" role="option" id={completionId + "-" + index} tabindex="-1"
          aria-selected={index === completionIndex} onpointermove={() => completionIndex = index}
          onmousedown={event => event.preventDefault()} onclick={() => acceptCommand(row)}>
          <span>{row.token}</span><small>{row.label}</small>
        </button>
      {/each}
    </div>
  {:else if lookupNotice}
    <div class="completion-list" role="status">{lookupNotice}</div>
  {/if}
  <div class="console-bottom">
    <div class="model-settings" role="group" aria-label="Model and reasoning">
      {#if meter && model?.status === "ready"}
        {@const revision = view.settings?.edit_revisions?.reasoning}
        {#key JSON.stringify([model.key, model.model, model.provider])}
          <ReasoningMeter bind:this={meterControl} {meter} {binding} requested={model.reasoning.requested ?? null} editable={!!revision}
            writable={!!revision && !!view.preference && !view.preference.busy && !view.preference.unsettled}
            open={event => openSettings(event, "reasoning")} select={(event, choice) => {
              if (!current(event) || !revision || view.preference?.busy || view.preference?.unsettled) return;
              directEdit = editPreference(binding, revision, { field: "reasoning", value: { kind: "selection", selection: choice } }) ?? null;
              if (view.editable && (returnToEditor || !matchMedia("(pointer: coarse)").matches)) editor?.focus({ preventScroll: true });
            }} />
        {/key}
      {/if}
      {#if view.settings}
        <button type="button" class="model" data-command="model" data-unavailable={model?.status !== "ready" && model?.status !== "pending" ? "true" : undefined}
          title="Browse Models" aria-label="Browse Models" aria-haspopup="dialog"
          data-binding={binding} onclick={(event) => openSettings(event)}>
          {model?.status === "ready" ? model.model : model?.status === "pending" ? "Models" : "Model unavailable · Setup"}
        </button>
      {/if}
    </div>
    <div class="composer-buttons">
      <button type="button" class="console-button" aria-label="Insert newline" disabled={!view.editable}
        title="Insert newline" data-binding={binding} onclick={insertNewline}>↵</button>
      <button type="submit" class="console-button send" aria-label="Send message" title="Send message"
        disabled={!view.canSend || readingImages}>↑</button>
    </div>
  </div>
</form>
{#if directEdit !== undefined && !settingsOpen && view.preference?.message && view.preference.applied !== directEdit}
  {@const reviewField = view.preference.unsettledField}
  {@const reviewSection: Section = reviewField === "model" || reviewField === "reasoning" || reviewField === "trust_mode" || reviewField === "escalation" ? reviewField : "reasoning"}
  <div class="delivery" role="status">{view.preference.message}
    {#if view.preference.unsettled && !view.preference.busy}
      <button type="button" class="console-button" data-binding={binding} onclick={(event) => openSettings(event, reviewSection)}>Review</button>
    {/if}
  </div>
{/if}
{#if settingsOpen && settings}
  {@const identity = binding}
  {#key settingsSection}
  <ComposerSettings {settings} openTheme={() => settingsSection = "theme"} setTheme={theme => { selectTrustTheme(theme); closeSettings(); }}
    openProviders={providerCommand() ? () => providerCommand()?.click() : undefined} browse={browseModels} close={closeSettings} section={settingsSection}
    preference={view.preference} edit={(revision, value) => editPreference(identity, revision, value)}
    check={() => checkPreference(identity)} retry={() => retryPreference(identity)} discard={() => discardPreference(identity)} />
  {/key}
{/if}
{#if (view.hasPending && (showPendingDelivery || view.canRetry)) || (!view.hasPending && (view.feedback || imageFeedback))}
  <div class="delivery">
    <span role="status">{view.hasPending ? (view.feedback || "Sending…") : imageFeedback || view.feedback}</span>
    {#if view.hasPending}
      <button type="button" class="console-button" disabled={!view.canCheck}
        data-binding={binding} onclick={(event) => { if (current(event)) checkDelivery(); }}>Check delivery</button>
      {#if view.canRetry}
        <button type="button" class="console-button" data-binding={binding} onclick={(event) => { if (current(event)) retry(); }}>Retry original send</button>
      {/if}
    {/if}
  </div>
{/if}

<dialog bind:this={quoteDialog} aria-label={quoteEdit?.original === undefined ? "Add quote" : "Edit quote"}
  onkeydown={(event) => { if (event.key === "Escape") event.stopPropagation(); }}
  onclose={() => { if (!quoteDialog?.open) quoteEdit = undefined; }}>
  {#if quoteEdit}
    <form class="dialog-form" onsubmit={saveQuote}>
      <h2>{quoteEdit.original === undefined ? "Add quote" : "Edit quote"}</h2>
      <textarea aria-label="Quote text" rows="6" bind:value={quoteEdit.text}></textarea>
      {#if quoteEdit.error}<p class="dialog-error" role="alert">{quoteEdit.error}</p>{/if}
      <div class="dialog-actions">
        <button type="button" onclick={() => quoteDialog?.close()}>Cancel</button>
        <button type="submit" class="primary">Save</button>
      </div>
    </form>
  {/if}
</dialog>

{/key}

<style>
  .completion-list {
    position: absolute; z-index: 4; inset-inline-start: -1px; inset-block-end: calc(100% + .45lh);
    inline-size: min(60ch, 100%); max-block-size: min(9.5lh, 34dvh); overflow-y: auto; overscroll-behavior: contain;
    padding: .3lh 1ch; background: var(--bg); border: 1px solid var(--console-border);
  }
  .completion-list button {
    width: 100%; display: flex; align-items: baseline; gap: 2ch; padding: .1lh 1ch;
    font: inherit; text-align: start; color: var(--accent); border: 0; background: transparent;
  }
  .completion-list small { color: var(--work-meta); font: inherit; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .completion-list [aria-selected="true"] { background: var(--work-hover); }
  .quote-preview { flex-basis: 100%; margin: 0; padding-inline: 2ch; max-height: 7lh; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; border-inline-start: 2px solid var(--accent); }
  .quote-attachment { display: inline-flex; gap: 1px; }
  dialog textarea { inline-size: 100%; resize: vertical; }
  .approval-strip { margin-block-end: .45rem; }
  .approval-strip .approval-link { background: var(--band); color: var(--warn); }
  .approval-count { margin-inline-start: .25em; color: var(--muted); }

  .attachment-strip {
    display: flex;
    flex-wrap: wrap;
    gap: .25rem .5rem;
    align-items: center;
    margin-block-end: .45rem;
    color: var(--muted);
    font-size: var(--fs-xs);
  }

  .attachment {
    display: inline-flex;
    align-items: center;
    gap: .5rem;
    min-inline-size: 0;
    max-inline-size: min(20ch, 100%);
    font: inherit;
  }

  .attachment-state { padding-inline: .45rem; }
  .attachment-strip .attachment { background: var(--band); }
  /* An attached image: a flat tile with a thumbnail, its number, name and size, and a remove cell. */
  .image-tile { display: inline-flex; align-items: stretch; min-inline-size: 0; max-inline-size: min(40ch, 100%); background: var(--band); }
  .tile-open { display: flex; align-items: center; gap: 1ch; min-inline-size: 0; padding: 0; border: 0; border-radius: 0; background: transparent; color: var(--fg); font: inherit; text-align: start; }
  .tile-open img { flex: none; inline-size: 48px; block-size: 48px; object-fit: cover; background: var(--code-bg); }
  .tile-text { display: grid; min-inline-size: 0; padding-inline-end: 1ch; line-height: 1.45; }
  .tile-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .tile-size { color: var(--faint); }
  .tile-remove { flex: none; inline-size: var(--row-h); border: 0; border-radius: 0; background: transparent; color: var(--accent); font: inherit; font-size: var(--fs-m); }
  .tile-open:is(:hover, :focus-visible), .tile-remove:not(:disabled):is(:hover, :focus-visible) { background: var(--work-hover); }
  .input-console[data-dropping] { outline: 2px dashed var(--accent); outline-offset: 2px; }
  .input-console,
  .approval-strip,
  .attachment-strip,
  .delivery {
    max-inline-size: var(--read-width);
    margin-inline: auto;
    font-family: var(--atman-mono);
  }

  /* The thin frame takes the colour of the permission mode, as in the terminal (Trust display colour). */
  .input-console {
    --frame: var(--console-border);
    position: relative;
    anchor-name: --active-console;
    border: 1px solid var(--frame);
    background: var(--bg);
    padding: 0;
    display: grid;
  }
  .input-console[data-trust="cyan"] { --frame: var(--accent); }
  .input-console[data-trust="green"] { --frame: var(--success); }
  .input-console[data-trust="yellow"] { --frame: var(--warn); }
  .input-console[data-trust="orange"] { --frame: color-mix(in srgb, var(--warn) 65%, var(--danger)); }
  .input-console[data-trust="red"] { --frame: var(--danger); }
  /* While the model works the frame is the quiet colour and fades there and back in 0.35 s (input_console.rs, streaming border). */
  .input-console { transition: border-color .35s; }
  .input-console[data-working][data-trust], .input-console[data-working] { --frame: var(--faint); }

  /* Focus is shown by the line at full strength; an unfocused frame dims subtly without breaking the inset chrome. */
  .input-console:not(:focus-within) { border-color: color-mix(in srgb, var(--frame) 70%, var(--bg)); }

  .console-target {
    color: var(--fg);
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    font-size: var(--fs-xs);
  }
  .jump-latest-anchor {
    position: relative;
    block-size: 0;
    max-inline-size: var(--read-width);
    margin-inline: auto;
    pointer-events: none;
    z-index: 3;
  }
  .console-button.latest {
    position: absolute;
    inset-block-end: 0.7rem;
    inset-inline-start: 50%;
    translate: -50% 0;
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: 0.4ch;
    min-block-size: var(--row-h);
    padding: 0.3rem 1.4ch;
    border: 1px solid var(--line);
    border-inline-start: 2px solid var(--accent);
    border-radius: 0;
    background: var(--panel);
    color: var(--fg);
    font-family: var(--atman-mono);
    font-size: var(--fs-xs);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .console-button.latest[data-unread="true"] {
    border-color: var(--accent);
    color: var(--accent);
  }
  .console-button.latest:not(:disabled):is(:hover, :focus-visible) {
    background: var(--work-hover);
    border-color: var(--accent);
    color: var(--accent);
  }
  @media (pointer: coarse) {
    .console-button.latest {
      min-block-size: 44px;
      padding-inline: 1.6ch;
    }
  }
  .console-top,
  .console-bottom {
    position: static;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.45rem;
    min-inline-size: 0;
    padding: 0.2rem 0.65rem;
    background: var(--surface);
    line-height: 1;
  }

  .console-top {
    min-block-size: 2rem;
    border-block-end: 1px solid var(--line);
  }

  .console-bottom {
    min-block-size: 2.1rem;
    border-block-start: 1px solid var(--line);
  }

  .input-heading,
  .top-controls,
  .trust,
  .model-settings,
  .composer-buttons {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    min-inline-size: 0;
  }

  .composer-buttons {
    flex: none;
  }

  .prompt,
  .send:not(:disabled) {
    color: var(--accent);
  }

  .prompt {
    padding-inline: 0.15rem;
    font-size: var(--fs);
    font-weight: bold;
  }

  .editor-stack {
    display: grid;
    position: relative;
  }

  .editor-stack > textarea,
  .ghost-overlay {
    grid-area: 1 / 1;
    --editor-padding: 0.65rem;
    padding: var(--editor-padding) 0.85rem;
    font: var(--fs)/1.5 var(--atman-mono);
  }

  .ghost-overlay {
    display: flex;
    align-items: baseline;
    pointer-events: none;
    user-select: none;
    color: var(--ghost-fg);
    overflow: hidden;
    min-inline-size: 0;
  }

  .ghost-text {
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ghost-key {
    flex-shrink: 0;
    margin-inline-start: 0.75ch;
    opacity: 0.7;
  }

  .ghost-accept-touch {
    display: none;
    position: absolute;
    inset-block-start: 0.35rem;
    inset-inline-end: 0.45rem;
    min-inline-size: 40px;
    min-block-size: 40px;
    border: 1px solid var(--line);
    border-radius: 0;
    background: var(--surface);
    color: var(--accent);
    font: var(--fs-xs)/1 var(--atman-mono);
    z-index: 2;
  }

  textarea {
    --editor-padding: 0.65rem;
    display: block;
    inline-size: 100%;
    field-sizing: content;
    min-block-size: min(32dvh, calc(3lh + 2 * var(--editor-padding)));
    max-block-size: min(36dvh, calc(12lh + 2 * var(--editor-padding)));
    padding: var(--editor-padding) 0.85rem;
    border: 0;
    resize: none;
    color: var(--fg);
    background: transparent;
    font: var(--fs)/1.5 var(--atman-mono);
    caret-color: var(--accent);
  }
  textarea::placeholder { color: var(--faint); }

  textarea:focus-visible {
    outline: 0;
  }

  .console-button {
    min-block-size: 1.85rem;
    padding: 0.2rem 0.55rem;
    border: 0;
    border-radius: 0;
    color: var(--muted);
    background: transparent;
    white-space: nowrap;
  }

  .console-button:disabled { opacity: 0.45; color: var(--muted); }
  .console-button.send:disabled { color: var(--faint); }

  .console-button:not(:disabled):hover {
    color: var(--fg);
    background: var(--hover);
  }

  .console-button.send:not(:disabled) {
    background: var(--accent);
    color: var(--on-accent);
    font-weight: 700;
    padding-inline: 0.85rem;
  }

  .console-button.send:not(:disabled):hover {
    background: color-mix(in srgb, var(--accent) 82%, var(--fg));
    color: var(--on-accent);
  }

  .latest,
  .trust,
  .model-settings,
  .delivery {
    font-size: var(--fs-xs);
  }

  .latest {
    color: var(--accent);
  }

  .trust-mode,
  .model {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    line-height: 1.2;
    padding-block: 0.2rem;
  }

  .model {
    min-inline-size: 0;
    border: 0;
    border-radius: 0;
    color: inherit;
    background: transparent;
    padding-inline: .45rem;
    font: inherit;
  }

  .model[data-unavailable="true"] {
    color: var(--warn);
  }

  .model:hover,
  .model:focus-visible {
    color: var(--fg);
    background: var(--hover);
  }

  .trust-mode {
    color: var(--muted);
  }

  .trust-mode[data-color="cyan"] { color: var(--accent); }
  .trust-mode[data-color="green"] { color: var(--success, var(--fg)); }
  .trust-mode[data-color="yellow"] { color: var(--warn, var(--fg)); }
  .trust-mode[data-color="orange"] { color: color-mix(in srgb, var(--warn) 65%, var(--danger)); }
  .trust-mode[data-color="red"] { color: var(--danger); }
  .divider { color: var(--faint); }

  .model-settings {
    color: var(--muted);
  }

  .delivery {
    display: flex;
    align-items: center;
    gap: 0.5rem 0.75rem;
    flex-wrap: wrap;
    margin-block-start: 0.65rem;
    color: var(--muted);
  }

  .delivery [role="status"] {
    flex: 1;
    overflow-wrap: anywhere;
  }

  @media (max-width: 430px) {
    .console-top, .console-bottom { padding: 0.15rem 0.45rem; }
    .console-button { min-block-size: 2.35rem; padding-inline: .45rem; }
    .console-top, .trust, .top-controls, .model-settings, .composer-buttons { gap: .18rem; }
    .console-target { max-inline-size: 12ch; }
    .top-controls > button, .composer-buttons button { min-inline-size: 2rem; }
    .editor-stack > textarea, .ghost-overlay { padding: 0.55rem 0.65rem; }
  }
  @media (pointer: coarse) {
    .editor-stack > textarea, .ghost-overlay { font-size: max(1rem, 16px); }
    .ghost-overlay { padding-inline-end: 3.25rem; }
    .ghost-key { display: none; }
    .ghost-accept-touch { display: inline-flex; align-items: center; justify-content: center; }
    .console-button, .model { min-block-size: 40px; }
    .composer-buttons button { min-inline-size: 42px; }
  }
</style>

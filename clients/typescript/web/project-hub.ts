/**
 * The Projects hub: a card grid, then one project's Sessions. Copied from the terminal's project panel
 * (crates/atman-tui/src/window/project_panel.rs): header with Sort S and Refresh R (:592), cards of seven lines with a
 * ▌ marker (:337), the SESSIONS list (:474), the inspector from 96 columns (:691), and the footer with the item range,
 * the hint, Pin / Archive / Delete and PREV / NEXT (:810). Flat and square: the marker is a 3px accent edge, hover and
 * selection are colour blocks. Keys as in handle_event (:1237): arrows, PageUp/PageDown, Enter, S, R, P, X, Delete, Esc.
 */
import { ageLabel } from "./session-state.ts";
import { showCutPath } from "./path-cut.ts";
import { columnPx } from "./shell-layout.ts";
import {
  actionLabels, cardState, cardsPerPage, gridColumns, gridStatus, hubSorts, moveSelection, movePage, nextSort, paging, projectAction,
  restoreSelection, sortProjects, noGoal, storageLabel,
  type Confirmation, type HubAction, type HubSort, type Project,
} from "./project-hub-model.ts";

export type HubRow = { id: string; title?: string; updated_at?: string | null; tail?: string; goal?: string | null };
export type HubGroup<Row extends HubRow> = { root: string; label: string; pinned: boolean; record?: Project; count?: number; sessions: Row[] };
export type HubChange = { kind: "pin"; pinned: boolean } | { kind: "archive"; archived: boolean } | { kind: "delete" };

export type HubEnv<Row extends HubRow> = {
  /** The same row the rail draws, so opening, renaming and the preview behave alike. */
  sessionNode(row: Row): HTMLElement;
  currentRoot(): string | undefined;
  canPin(): boolean;
  canEdit(): boolean;
  /** Resolves to an error message, or undefined once the change is written. */
  mutate(record: Project, change: HubChange): Promise<string | undefined>;
  refresh(): void;
  /** Milliseconds clock for the confirm lockout; tests pass their own. */
  now?(): number;
  loading(): boolean;
  error(): string | undefined;
  directoryControls(): HTMLElement[];
  /** Controls the host wants under the grid (the landing page keeps New Session here). */
  extra?(): HTMLElement[];
  sessions: {
    sort(root: string): HubSort;
    setSort(root: string, sort: HubSort): void;
    ensure(root: string): void;
    loading(root: string): boolean;
    error(root: string): string | undefined;
    more(root: string): boolean;
    loadMore(root: string): void;
  };
};

/** Milliseconds after Archive or Delete asks before a second press can confirm it (a double click is faster than this). */
const confirmLockout = 400;

type Entry<Row extends HubRow> = { project: Project; group: HubGroup<Row>; virtual: boolean };

const node = <K extends keyof HTMLElementTagNameMap>(tag: K, className = "", text = ""): HTMLElementTagNameMap[K] => {
  const made = document.createElement(tag);
  if (className) made.className = className;
  if (text) made.textContent = text;
  return made;
};
function control(text: string, label: string, run: () => void, className = "ph-button"): HTMLButtonElement {
  const made = node("button", className, text);
  made.type = "button";
  made.setAttribute("aria-label", label);
  made.title = label;
  made.addEventListener("click", run);
  return made;
}
const typing = (target: EventTarget | null) => target instanceof HTMLElement &&
  (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName));
const newest = <Row extends HubRow>(rows: readonly Row[]): Row | undefined =>
  rows.reduce<Row | undefined>((best, row) => (!best || (row.updated_at ?? "") > (best.updated_at ?? "") ? row : best), undefined);

export function createProjectHub<Row extends HubRow>(env: HubEnv<Row>) {
  let container: HTMLElement | undefined;
  let observer: ResizeObserver | undefined;
  let groups: HubGroup<Row>[] = [];
  let entries: Entry<Row>[] = [];
  let view: "grid" | "detail" = "grid";
  let sort: HubSort = "newest_first";
  let selected: string | undefined;
  let selectedIndex = 0;
  let confirmation: Confirmation;
  let notice = "";
  let busy = false;
  let armedAt = 0;
  /** Counts the user's own moves between cards and views, so a slow write can tell whether they moved on. */
  let navigations = 0;
  let columns = 1;
  let perPage = 4;
  let frame = 0;
  let measured = "";
  let inspected: Row | undefined;
  let wideInspector = false;

  const current = () => entries[selectedIndex];
  const isCurrent = (entry: Entry<Row> | undefined) => !!entry && env.currentRoot() === entry.group.root;

  function build(next: HubGroup<Row>[]): void {
    groups = next;
    const all = next.map((group): Entry<Row> => group.record
      ? { project: group.record, group, virtual: false }
      : { project: { fingerprint: "-" + group.root, display_name: group.label, project_root: group.root, pinned: false, archived: false, last_opened: "" },
          group, virtual: true });
    const order = sortProjects(all.map((entry) => entry.project), sort);
    const by = new Map(all.map((entry) => [entry.project.fingerprint, entry]));
    entries = order.map((project) => by.get(project.fingerprint)!);
    const gone = selected !== undefined && !entries.some((entry) => entry.project.fingerprint === selected);
    selectedIndex = restoreSelection(entries.map((entry) => entry.project), selected, selectedIndex);
    selected = entries[selectedIndex]?.project.fingerprint;
    if (view === "detail" && gone) {
      // The project the user opened left the directory: never show a neighbour's Sessions and actions under its name. Our own
      // Delete also lands here while its write is in flight; that one is expected and says nothing.
      view = "grid";
      confirmation = undefined;
      if (!busy) notice = "That project is no longer in the directory";
    }
    if (view === "detail" && !entries[selectedIndex]) view = "grid";
  }

  function select(index: number, focus = false): void {
    const moved = moveSelection(0, index, entries.length);
    if (moved === selectedIndex && !focus) return;
    selectedIndex = moved;
    navigations++;
    selected = entries[moved]?.project.fingerprint;
    confirmation = undefined;
    notice = "";
    paint(focus ? { key: selected } : undefined);
  }

  function open(index: number): void {
    selectedIndex = moveSelection(0, index, entries.length);
    navigations++;
    selected = entries[selectedIndex]?.project.fingerprint;
    confirmation = undefined;
    notice = "";
    const entry = current();
    if (!entry) return;
    view = "detail";
    env.sessions.ensure(entry.group.root);
    paint({ back: true });
  }

  function back(): void {
    navigations++;
    view = "grid";
    confirmation = undefined;
    paint({ key: selected });
  }

  async function act(action: HubAction): Promise<void> {
    const entry = current();
    if (!entry || busy) return;
    if (entry.virtual) { notice = "Sessions without a registered project cannot be pinned, archived or deleted"; paint(); return; }
    if ((action === "pin" && !env.canPin()) || (action !== "pin" && !env.canEdit())) { notice = "This host cannot change Projects"; paint(); return; }
    const clock = env.now?.() ?? performance.now();
    const asked = confirmation?.fingerprint === entry.project.fingerprint && confirmation.action === action;
    const step = projectAction(action, entry.project, isCurrent(entry), confirmation);
    // The Confirm label replaces the button in place, so the second click of a double click lands on it. A confirming press
    // right after the arming press is the same gesture, not a decision: keep the question open and write nothing.
    if (asked && step.kind === "edit" && clock - armedAt < confirmLockout) return;
    confirmation = step.confirmation;
    if (step.kind === "notice") { notice = step.text; paint(); return; }
    if (step.kind === "confirm") { armedAt = clock; notice = ""; paint({ action }); return; }
    notice = "";
    busy = true;
    paint({ action });
    const before = navigations;
    const failure = await env.mutate(entry.project, step.change);
    busy = false;
    if (navigations !== before) {
      // The user went on to another card or view while the write ran: the result is not theirs to see under that card, and
      // the focus stays where they put it. A failure still has to be told, so it names its project.
      if (failure) notice = `${entry.project.display_name}: ${failure}`;
      paint();
      return;
    }
    notice = failure ?? "";
    if (!failure && step.change.kind === "delete") view = "grid";
    // Keep the action button focused only while the focus is still on it (or lost with the redrawn button).
    const active = document.activeElement;
    paint(!(active instanceof HTMLElement) || active === document.body || remembered()?.action ? { action } : undefined);
  }

  function sortNow(): void {
    const entry = current();
    if (view === "detail" && entry) {
      env.sessions.setSort(entry.group.root, nextSort(env.sessions.sort(entry.group.root)));
      paint({ sort: true });
      return;
    }
    sort = nextSort(sort);
    build(groups);
    paint({ sort: true });
  }

  function key(event: KeyboardEvent): void {
    if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || event.isComposing || typing(event.target)) return;
    // A held key repeats keydown. For a project action the repeat would be a second, unintended press: it must not confirm
    // Archive or Delete, nor pin and unpin in a loop. Enter held on a focused action button repeats its click the same way.
    if (event.repeat) {
      const held = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-action]") : null;
      const pressesButton = (event.key === "Enter" || event.key === " ") && ["pin", "archive", "delete"].includes(held?.dataset.action ?? "");
      if (pressesButton || ["p", "P", "x", "X", "Delete"].includes(event.key)) { event.preventDefault(); return; }
    }
    const grid = view === "grid";
    const handled = (run: () => void) => { event.preventDefault(); run(); };
    switch (event.key) {
      case "ArrowLeft": if (grid) handled(() => select(selectedIndex - 1, true)); break;
      case "ArrowRight": if (grid) handled(() => select(selectedIndex + 1, true)); break;
      case "ArrowUp": if (grid) handled(() => select(selectedIndex - columns, true)); else stepSession(event, -1); break;
      case "ArrowDown": if (grid) handled(() => select(selectedIndex + columns, true)); else stepSession(event, 1); break;
      case "PageUp": if (grid) handled(() => select(movePage(selectedIndex, -1, perPage, entries.length), true)); else stepSession(event, -5); break;
      case "PageDown": if (grid) handled(() => select(movePage(selectedIndex, 1, perPage, entries.length), true)); else stepSession(event, 5); break;
      case "Escape": if (!grid) handled(back); break;
      case "s": case "S": handled(sortNow); break;
      case "r": case "R": handled(() => env.refresh()); break;
      case "p": case "P": handled(() => void act("pin")); break;
      case "x": case "X": handled(() => void act("archive")); break;
      case "Delete":
        // A Session row owns its own Delete (rename or delete that Session); only the project footer's key reaches here.
        if (!(event.target instanceof Element && event.target.closest(".ph-sessions"))) handled(() => void act("delete"));
        break;
    }
  }
  function stepSession(event: KeyboardEvent, delta: number): void {
    const rows = [...(container?.querySelectorAll<HTMLElement>(".ph-sessions .session-row") ?? [])];
    if (!rows.length) return;
    const index = rows.findIndex((row) => row === event.target || row.contains(event.target as Node));
    const next = rows[Math.min(rows.length - 1, Math.max(0, (index < 0 ? (delta < 0 ? rows.length : -1) : index) + delta))];
    event.preventDefault();
    next?.focus();
  }

  function measure(board: HTMLElement): void {
    const line = 20;
    const width = board.clientWidth / columnPx;
    const next = { columns: gridColumns(width), perPage: cardsPerPage(gridColumns(width), Math.floor(board.clientHeight / line), 7) };
    const signature = `${next.columns}/${next.perPage}`;
    if (signature === measured) return;
    measured = signature;
    columns = next.columns;
    perPage = next.perPage;
    cancelAnimationFrame(frame);
    // The page follows the selection (paging()), so a resize never changes the project Enter opens.
    frame = requestAnimationFrame(() => paint());
  }

  type Focus = { key?: string | undefined; action?: HubAction; back?: boolean; sort?: boolean };
  function paint(focus?: Focus): void {
    if (!container?.isConnected) return;
    const keep = focus ?? remembered();
    const root = node("section", "project-hub");
    root.setAttribute("aria-label", "Projects");
    root.dataset.view = view;
    root.addEventListener("keydown", key);
    const entry = current();
    root.append(header(entry));
    const main = node("div", "ph-main");
    const board = node("div", view === "grid" ? "ph-board ph-grid" : "ph-board ph-detail");
    main.append(board);
    root.append(main);
    if (view === "grid") renderGrid(board); else if (entry) renderDetail(board, entry);
    const wide = (container.clientWidth || 0) / columnPx >= 96;
    wideInspector = wide;
    let inspectorEl: HTMLElement | undefined;
    if (wide && entry) {
      inspectorEl = node("aside", "ph-inspector");
      inspectorEl.setAttribute("aria-label", "Selected project");
      main.append(inspectorEl);
      drawInspectorInto(inspectorEl, entry);
      main.classList.add("ph-with-inspector");
    }
    inspector = inspectorEl;
    root.append(footer(entry));
    const more = [...env.directoryControls(), ...(env.extra?.() ?? [])];
    if (more.length) { const tail = node("div", "ph-more"); tail.append(...more); root.append(tail); }
    container.replaceChildren(root);
    observer ??= new ResizeObserver(() => {
      const nextWide = ((container?.clientWidth || 0) / columnPx) >= 96;
      if (nextWide !== wideInspector) {
        cancelAnimationFrame(frame);
        frame = requestAnimationFrame(() => paint());
        return;
      }
      const board = container?.querySelector<HTMLElement>(".ph-board");
      if (board && view === "grid") measure(board);
    });
    observer.disconnect();
    observer.observe(container);
    const boardNow = root.querySelector<HTMLElement>(".ph-board");
    if (boardNow && view === "grid") measure(boardNow);
    restoreFocus(root, keep);
  }

  /** What had the focus before this redraw, so keys and refreshes never drop it to the page. */
  function remembered(): Focus | undefined {
    const active = document.activeElement;
    if (!(active instanceof HTMLElement) || !container?.contains(active)) return undefined;
    if (active.dataset.key) return { key: active.dataset.key };
    if (active.dataset.action === "back") return { back: true };
    if (active.dataset.action === "sort") return { sort: true };
    const action = active.dataset.action;
    return action === "pin" || action === "archive" || action === "delete" ? { action } : undefined;
  }
  function restoreFocus(root: HTMLElement, focus: Focus | undefined): void {
    if (!focus) return;
    const target = focus.key ? root.querySelector<HTMLElement>(`[data-key="${CSS.escape(focus.key)}"]`)
      : focus.back ? root.querySelector<HTMLElement>('[data-action="back"]')
      : focus.sort ? root.querySelector<HTMLElement>('[data-action="sort"]')
      : focus.action ? root.querySelector<HTMLElement>(`[data-action="${focus.action}"]`) : null;
    target?.focus({ preventScroll: false });
  }

  function header(entry: Entry<Row> | undefined): HTMLElement {
    const head = node("header", "ph-head");
    const text = node("div", "ph-title");
    const name = entry?.project.display_name ?? "PROJECT";
    text.append(
      node("span", "ph-eyebrow", view === "grid" ? `ALL WORKSPACES  /  ${entries.length} KNOWN` : `PROJECT  /  ${name.toUpperCase()}`),
      node("h2", "", view === "grid" ? "Projects" : "Sessions"),
    );
    const sub = node("p", "ph-sub");
    sub.setAttribute("role", "status");
    const error = env.error();
    if (error) sub.textContent = error;
    else if (env.loading()) { sub.append(node("span", "loading-mark"), document.createTextNode(entries.length ? "Updating" : "Loading projects")); }
    else if (view === "grid") sub.textContent = "Resume work from a project, then choose its session.";
    else if (entry) showCutPath(sub, entry.group.root);
    text.append(sub);
    const tools = node("div", "ph-tools");
    const mode = view === "detail" && entry ? env.sessions.sort(entry.group.root) : sort;
    const label = hubSorts.find((item) => item.value === mode)?.label ?? "";
    const sortButton = control("Sort  S", `Sort by ${label}. Activate to change.`, sortNow);
    sortButton.dataset.action = "sort";
    const refresh = control(env.loading() ? "◐ Refresh" : "Refresh  R", "Refresh the Projects directory", () => env.refresh());
    refresh.dataset.action = "refresh";
    refresh.setAttribute("aria-disabled", String(env.loading()));
    tools.append(node("span", "ph-sort-label", label), sortButton, refresh);
    head.append(text, tools);
    return head;
  }

  function renderGrid(board: HTMLElement): void {
    board.setAttribute("role", "group");
    board.setAttribute("aria-label", "Projects, arrows select, Enter opens");
    board.style.setProperty("--ph-columns", String(columns));
    if (!entries.length) {
      board.append(node("p", "ph-empty", env.loading() || env.error() ? "" : "No projects registered yet. Start atman inside a project to add it."));
      return;
    }
    const page = paging(selectedIndex, perPage, entries.length);
    const first = page.page * page.perPage;
    entries.slice(first, first + page.perPage).forEach((entry, offset) => {
      const index = first + offset;
      const state = cardState(entry.project);
      const card = node("button", "ph-card");
      card.type = "button";
      card.dataset.key = entry.project.fingerprint;
      card.dataset.project = entry.group.root;
      card.setAttribute("aria-current", String(index === selectedIndex));
      const count = entry.group.count ?? entry.group.sessions.length;
      const latest = newest(entry.group.sessions);
      card.setAttribute("aria-label", `${entry.project.display_name}, ${state.text.toLowerCase()}, ${count} sessions. Open its sessions.`);
      const title = node("span", "ph-card-title");
      title.append(node("strong", "", entry.project.display_name), node("span", "ph-pin", entry.project.pinned ? "PINNED" : ""));
      const path = node("span", "ph-card-path");
      showCutPath(path, entry.group.root);
      // project_panel.rs:415: the goal of the newest Session, else its title.
      card.append(title, path, node("span", "ph-card-summary", latest?.goal || latest?.title || "No recent session activity"),
        node("span", "ph-card-state", `${state.dot} ${state.text}  ·  ${count} sessions`));
      card.dataset.tone = state.tone;
      card.addEventListener("click", () => open(index));
      card.addEventListener("focus", () => { if (selectedIndex !== index) { selectedIndex = index; navigations++; selected = entry.project.fingerprint; confirmation = undefined; notice = ""; softSelect(); } });
      board.append(card);
    });
  }

  /** Keyboard or pointer focus moved to another card: mark it and refresh the footer and inspector without a redraw. */
  function softSelect(): void {
    if (!container) return;
    container.querySelectorAll<HTMLElement>(".ph-card").forEach((card) => card.setAttribute("aria-current", String(card.dataset.key === selected)));
    const entry = current();
    if (inspector && entry) drawInspector(entry);
    const old = container.querySelector(".ph-foot");
    if (old) old.replaceWith(footer(entry));
  }

  function renderDetail(board: HTMLElement, entry: Entry<Row>): void {
    const top = control("‹ Projects", "Back to Projects", back);
    top.dataset.action = "back";
    const rows = entry.group.sessions;
    const list = node("div", "ph-sessions");
    list.setAttribute("role", "group");
    list.setAttribute("aria-label", `Sessions in ${entry.project.display_name}`);
    const root = entry.group.root;
    const label = node("p", "ph-section");
    label.append(node("strong", "", "SESSIONS"), node("span", "", `  ${entry.group.count ?? rows.length}`));
    board.append(top, label);
    if (!rows.length) board.append(node("p", "ph-empty", env.sessions.loading(root) ? "Loading Sessions…" : "No sessions recorded for this project."));
    for (const row of rows) {
      const item = env.sessionNode(row);
      item.classList.add("ph-session");
      item.addEventListener("focusin", () => { inspected = row; if (inspector && current()) drawInspector(current()!); });
      list.append(item);
    }
    board.append(list);
    const failure = env.sessions.error(root);
    if (failure) board.append(node("p", "ph-error", failure));
    if (env.sessions.more(root) || failure) {
      const more = control(failure ? "Retry" : "More Sessions", `${failure ? "Retry" : "Load more"} Sessions in ${entry.project.display_name}`, () => env.sessions.loadMore(root));
      more.setAttribute("aria-disabled", String(env.sessions.loading(root)));
      board.append(more);
    }
  }

  let inspector: HTMLElement | undefined;

  function drawInspector(entry: Entry<Row>): void {
    if (inspector) drawInspectorInto(inspector, entry);
  }

  function drawInspectorInto(target: HTMLElement, entry: Entry<Row>): void {
    const rows = entry.group.sessions;
    const recent = view === "detail" ? (inspected && rows.includes(inspected) ? inspected : rows[0]) : newest(rows);
    const state = cardState(entry.project);
    const field = (name: string, value: string, className = "") => [node("dt", "", name), node("dd", className, value)];
    const age = recent ? ageLabel(recent.updated_at, Date.now()) : "";
    const list = node("dl", "ph-fields");
    list.append(
      ...field(view === "detail" ? "SESSION" : "PROJECT", view === "detail" ? recent?.title || "No session selected" : entry.project.display_name, "ph-strong"),
      ...field("STATE", `${state.dot} ${state.text}`, `ph-tone-${state.tone}`),
      ...field(view === "detail" ? "ACTIVITY" : "RECENT ACTIVITY", recent?.tail || recent?.title || "No recent session activity"),
      ...field("UPDATED", recent ? (age === "now" || !age ? age : `${age} ago`) : "NO SESSION"),
      // project_panel.rs:735 and :789: the goal of the shown Session, and where the project keeps its data.
      ...field("GOAL", recent?.goal || noGoal),
      ...field("PROJECT STORAGE", storageLabel(entry.project), "ph-strong ph-tone-ok"),
    );
    target.replaceChildren(list);
  }

  function footer(entry: Entry<Row> | undefined): HTMLElement {
    const foot = node("footer", "ph-foot");
    const summary = node("div", "ph-summary");
    let pages = 1;
    let page = 0;
    if (view === "grid") {
      const state = paging(selectedIndex, perPage, entries.length);
      pages = state.pages;
      page = state.page;
      summary.append(node("strong", "", gridStatus(state)), node("span", "", "ARROWS SELECT  ·  ENTER OPEN"));
    } else {
      summary.append(node("strong", "", `SESSIONS ${String(entry?.group.count ?? entry?.group.sessions.length ?? 0).padStart(2, "0")}`),
        node("span", "", "↑↓ SELECT  ·  ENTER OPEN  ·  ESC PROJECTS"));
    }
    const live = node("p", "ph-notice", notice);
    live.title = notice;
    live.setAttribute("role", "status");
    summary.append(live);
    const actions = node("div", "ph-actions");
    actions.setAttribute("role", "group");
    actions.setAttribute("aria-label", "Project actions");
    if (entry) {
      const labels = actionLabels(entry.project, confirmation);
      const archivedNotCurrent = entry.project.archived && !isCurrent(entry);
      for (const [action, enabled] of [["pin", true], ["archive", true], ["delete", archivedNotCurrent]] as const) {
        const button = control(labels[action], `${labels[action].replace(/^\[[^\]]+\]\s*/, "")} project ${entry.project.display_name}`, () => void act(action));
        button.dataset.action = action;
        button.classList.toggle("ph-asking", confirmation?.action === action && confirmation.fingerprint === entry.project.fingerprint);
        button.setAttribute("aria-disabled", String(!enabled || busy));
        if (busy) button.setAttribute("aria-busy", "true");
        actions.append(button);
      }
    }
    foot.append(summary, actions);
    if (view === "grid" && pages > 1) {
      const turn = node("div", "ph-pages");
      const prev = control("‹ PREV", "Previous page of Projects", () => select(movePage(selectedIndex, -1, perPage, entries.length)));
      const next = control("NEXT ›", "Next page of Projects", () => select(movePage(selectedIndex, 1, perPage, entries.length)));
      prev.setAttribute("aria-disabled", String(page === 0));
      next.setAttribute("aria-disabled", String(page + 1 >= pages));
      turn.append(prev, next);
      foot.append(turn);
    }
    return foot;
  }

  return {
    mount(into: HTMLElement): () => void {
      container = into;
      measured = "";
      return () => {
        cancelAnimationFrame(frame);
        observer?.disconnect();
        observer = undefined;
        if (container === into) container = undefined;
      };
    },
    render(next: HubGroup<Row>[]): void {
      build(next);
      if (view === "detail") { const entry = current(); if (entry) env.sessions.ensure(entry.group.root); }
      paint();
    },
  };
}

/**
 * The Projects hub's rules, copied from the terminal's project panel (crates/atman-tui/src/window/project_panel.rs)
 * and kept free of DOM so they can be tested: paging that keeps the selected project, the sort order, and the
 * Pin / Archive / Delete gates with their confirm step.
 */
import type { Dtos } from "../src/index.ts";

export type Project = Dtos["ProjectListEntry"];
export type HubSort = "newest_first" | "oldest_first" | "name_ascending";
export type HubAction = "pin" | "archive" | "delete";

export const hubSorts: readonly { value: HubSort; label: string }[] = [
  { value: "newest_first", label: "Newest first" },
  { value: "oldest_first", label: "Oldest first" },
  { value: "name_ascending", label: "Name A–Z" },
];

/** project_hub.rs ProjectSort::ALL cycles in this order. */
export function nextSort(sort: HubSort): HubSort {
  const index = hubSorts.findIndex((entry) => entry.value === sort);
  return hubSorts[(index + 1) % hubSorts.length]!.value;
}

/** project_panel.rs:224 sort_directory: archived last, pinned first, then the chosen order, then the fingerprint. */
export function sortProjects(projects: readonly Project[], sort: HubSort): Project[] {
  const order = (a: Project, b: Project): number => {
    if (sort === "newest_first") return b.last_opened.localeCompare(a.last_opened);
    if (sort === "oldest_first") return a.last_opened.localeCompare(b.last_opened);
    return a.display_name.toLowerCase().localeCompare(b.display_name.toLowerCase());
  };
  return [...projects].sort((a, b) =>
    Number(a.archived) - Number(b.archived) || Number(b.pinned) - Number(a.pinned) || order(a, b) ||
    a.fingerprint.localeCompare(b.fingerprint));
}

/** project_panel.rs:337 render_grid: two columns from 78 columns wide, one below. */
export function gridColumns(widthCh: number): number {
  return widthCh >= 78 ? 2 : 1;
}

/** Cards that fit: each card is `cardRows` tall with a one-row gap (render_grid computes (height + 1) / (CARD_HEIGHT + 1)). */
export function cardsPerPage(columns: number, heightRows: number, cardRows = 7): number {
  return Math.max(1, Math.max(1, Math.floor((heightRows + 1) / (cardRows + 1))) * columns);
}

export type Paging = { selected: number; page: number; perPage: number; count: number; pages: number };

/** The page always follows the selection, never the other way round, so a resize cannot change what Enter opens. */
export function paging(selected: number, perPage: number, count: number): Paging {
  const per = Math.max(1, perPage);
  const clamped = Math.min(Math.max(0, selected), Math.max(0, count - 1));
  return { selected: clamped, page: Math.floor(clamped / per), perPage: per, count, pages: Math.max(1, Math.ceil(count / per)) };
}

/** project_panel.rs:156 move_selection. */
export function moveSelection(selected: number, delta: number, count: number): number {
  if (count === 0) return 0;
  return Math.min(Math.max(0, selected + delta), count - 1);
}

/** project_panel.rs:168 move_page: lands on the first card of the new page. */
export function movePage(selected: number, delta: number, perPage: number, count: number): number {
  if (count === 0) return 0;
  const pages = Math.ceil(count / perPage);
  const page = Math.min(Math.max(0, Math.floor(selected / perPage) + delta), pages - 1);
  return Math.min(page * perPage, count - 1);
}

/** The selection survives a re-sort or a refresh by identity (project_panel.rs:240 restore_selection). */
export function restoreSelection(projects: readonly Project[], fingerprint: string | undefined, previous: number): number {
  const found = fingerprint === undefined ? -1 : projects.findIndex((project) => project.fingerprint === fingerprint);
  return found >= 0 ? found : Math.min(previous, Math.max(0, projects.length - 1));
}

/** "PROJECTS 01–06 OF 12   ·   PAGE 01 / 02" (project_panel.rs:828). */
export function gridStatus(p: Paging): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  const start = p.count === 0 ? 0 : p.page * p.perPage + 1;
  const end = Math.min((p.page + 1) * p.perPage, p.count);
  return `PROJECTS ${pad(start)}–${pad(end)} OF ${pad(p.count)}   ·   PAGE ${pad(p.page + 1)} / ${pad(p.pages)}`;
}

export type Confirmation = { fingerprint: string; action: "archive" | "delete" } | undefined;
export type HubStep =
  | { kind: "edit"; change: { kind: "archive"; archived: boolean } | { kind: "delete" } | { kind: "pin"; pinned: boolean }; confirmation: undefined }
  | { kind: "confirm"; confirmation: NonNullable<Confirmation> }
  | { kind: "notice"; text: string; confirmation: undefined };

/**
 * project_panel.rs:263 project_action. Pin writes at once. Archiving asks twice. Unarchiving writes at once.
 * Delete needs the project archived first and not the one in use, then asks twice.
 */
export function projectAction(action: HubAction, project: Project, current: boolean, confirmation: Confirmation): HubStep {
  if (action === "pin") return { kind: "edit", change: { kind: "pin", pinned: !project.pinned }, confirmation: undefined };
  if (action === "archive" && project.archived) return { kind: "edit", change: { kind: "archive", archived: false }, confirmation: undefined };
  if (action === "delete") {
    if (!project.archived) return { kind: "notice", text: "Archive this project before deleting it", confirmation: undefined };
    if (current) return { kind: "notice", text: "Switch away before deleting the active project", confirmation: undefined };
  }
  const next = { fingerprint: project.fingerprint, action } as NonNullable<Confirmation>;
  if (confirmation?.fingerprint === next.fingerprint && confirmation.action === action) {
    return { kind: "edit", change: action === "archive" ? { kind: "archive", archived: true } : { kind: "delete" }, confirmation: undefined };
  }
  return { kind: "confirm", confirmation: next };
}

/** The label of each action button for the selected project (project_panel.rs:870). */
export function actionLabels(project: Project, confirmation: Confirmation): Record<HubAction, string> {
  const asked = (action: "archive" | "delete") => confirmation?.fingerprint === project.fingerprint && confirmation.action === action;
  return {
    pin: project.pinned ? "[P] Unpin" : "[P] Pin",
    archive: asked("archive") ? "[X] Confirm" : project.archived ? "[X] Unarchive" : "[X] Archive",
    delete: asked("delete") ? "[Del] Confirm" : "[Del] Delete",
  };
}

/**
 * The state line of a card (project_panel.rs:401 in render_grid, :714 in render_inspector): a missing directory first, then archived,
 * then available. The terminal reads a project whose details have not arrived as MISSING PATH. The web would then call a project
 * missing when its host sends no path check (an older host) or when a Session group has no registered project, so those read UNKNOWN.
 */
export function cardState(project: Project): { dot: string; text: string; tone: "ok" | "warn" | "muted" } {
  if (project.path_available === false) return { dot: "○", text: "MISSING PATH", tone: "warn" };
  if (project.archived) return { dot: "○", text: "ARCHIVED", tone: "warn" };
  if (project.path_available === true) return { dot: "●", text: "AVAILABLE", tone: "ok" };
  return { dot: "○", text: "UNKNOWN", tone: "muted" };
}

/** The PROJECT STORAGE value (project_panel.rs:706): GLOBAL or LOCAL, UNKNOWN when the host could not read the configuration. */
export function storageLabel(project: Project): string {
  return project.storage_scope === "global" ? "GLOBAL" : project.storage_scope === "local" ? "LOCAL" : "UNKNOWN";
}

/** What the GOAL field shows when the Session has no goal the host could read (project_panel.rs:737). */
export const noGoal = "No goal saved";

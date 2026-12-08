import { expect, test } from "bun:test";
import {
  actionLabels, cardState, cardsPerPage, gridColumns, noGoal, storageLabel, gridStatus, moveSelection, movePage, nextSort, paging, projectAction, restoreSelection, sortProjects,
  type Project,
} from "../web/project-hub-model.ts";

const project = (name: string, extra: Partial<Project> = {}): Project => ({
  fingerprint: name.padEnd(16, "0"), display_name: name, project_root: "/work/" + name,
  pinned: false, archived: false, last_opened: "2026-12-01T00:00:00Z", ...extra,
});

test("the state of a project reads the path check first, then archived, and says UNKNOWN when the host sent no check", () => {
  expect(cardState(project("a", { path_available: false, archived: true }))).toMatchObject({ text: "MISSING PATH", tone: "warn" });
  expect(cardState(project("a", { path_available: true, archived: true }))).toMatchObject({ text: "ARCHIVED", tone: "warn" });
  expect(cardState(project("a", { path_available: true }))).toMatchObject({ text: "AVAILABLE", tone: "ok" });
  expect(cardState(project("a"))).toMatchObject({ text: "UNKNOWN", tone: "muted" });
  expect(storageLabel(project("a", { storage_scope: "global" }))).toBe("GLOBAL");
  expect(storageLabel(project("a", { storage_scope: "local" }))).toBe("LOCAL");
  expect(storageLabel(project("a"))).toBe("UNKNOWN");
  expect(noGoal).toBe("No goal saved");
});

test("sort puts archived last and pinned first, then the chosen order", () => {
  const rows = [
    project("b", { last_opened: "2026-12-02T00:00:00Z" }), project("a", { last_opened: "2026-12-03T00:00:00Z" }),
    project("z", { archived: true }), project("p", { pinned: true, last_opened: "2026-11-01T00:00:00Z" }),
  ];
  expect(sortProjects(rows, "newest_first").map((row) => row.display_name)).toEqual(["p", "a", "b", "z"]);
  expect(sortProjects(rows, "oldest_first").map((row) => row.display_name)).toEqual(["p", "b", "a", "z"]);
  expect(sortProjects(rows, "name_ascending").map((row) => row.display_name)).toEqual(["p", "a", "b", "z"]);
  expect(nextSort("name_ascending")).toBe("newest_first");
});

test("the grid has two columns from 78 columns and a page follows the selection after a resize", () => {
  expect(gridColumns(77)).toBe(1);
  expect(gridColumns(78)).toBe(2);
  expect(cardsPerPage(2, 15)).toBe(4);
  expect(cardsPerPage(1, 3)).toBe(1);
  // Project 7 is selected on a page of 4 (page 2); a taller window holds 6: the page moves, the selection does not.
  expect(paging(6, 4, 12)).toMatchObject({ selected: 6, page: 1, pages: 3 });
  expect(paging(6, 6, 12)).toMatchObject({ selected: 6, page: 1, pages: 2 });
  expect(paging(6, 12, 12)).toMatchObject({ selected: 6, page: 0, pages: 1 });
  expect(paging(99, 4, 12).selected).toBe(11);
  expect(paging(0, 4, 0)).toMatchObject({ selected: 0, page: 0, pages: 1 });
});

test("arrows clamp, page keys land on the first card of the page, and a refresh keeps the project by identity", () => {
  expect(moveSelection(0, -1, 5)).toBe(0);
  expect(moveSelection(4, 2, 5)).toBe(4);
  expect(moveSelection(1, 2, 5)).toBe(3);
  expect(movePage(5, 1, 4, 10)).toBe(8);
  expect(movePage(8, 1, 4, 10)).toBe(8);
  expect(movePage(5, -1, 4, 10)).toBe(0);
  const rows = [project("a"), project("b"), project("c")];
  expect(restoreSelection(rows, rows[2]!.fingerprint, 0)).toBe(2);
  expect(restoreSelection(rows, "gone", 5)).toBe(2);
  expect(restoreSelection([], undefined, 3)).toBe(0);
});

test("the footer counts items and pages as the terminal does", () => {
  expect(gridStatus(paging(0, 4, 10))).toBe("PROJECTS 01–04 OF 10   ·   PAGE 01 / 03");
  expect(gridStatus(paging(9, 4, 10))).toBe("PROJECTS 09–10 OF 10   ·   PAGE 03 / 03");
  expect(gridStatus(paging(0, 4, 0))).toBe("PROJECTS 00–00 OF 00   ·   PAGE 01 / 01");
});

test("Pin writes at once, Archive and Delete ask twice, and Delete needs an archived project that is not in use", () => {
  const live = project("live");
  const archived = project("old", { archived: true });
  expect(projectAction("pin", live, false, undefined)).toEqual({ kind: "edit", change: { kind: "pin", pinned: true }, confirmation: undefined });
  const asked = projectAction("archive", live, false, undefined);
  expect(asked).toEqual({ kind: "confirm", confirmation: { fingerprint: live.fingerprint, action: "archive" } });
  expect(projectAction("archive", live, false, asked.confirmation)).toEqual({ kind: "edit", change: { kind: "archive", archived: true }, confirmation: undefined });
  expect(projectAction("archive", archived, false, undefined)).toEqual({ kind: "edit", change: { kind: "archive", archived: false }, confirmation: undefined });
  expect(projectAction("delete", live, false, undefined)).toMatchObject({ kind: "notice", text: "Archive this project before deleting it" });
  expect(projectAction("delete", archived, true, undefined)).toMatchObject({ kind: "notice", text: "Switch away before deleting the active project" });
  const first = projectAction("delete", archived, false, undefined);
  expect(first.kind).toBe("confirm");
  // A confirmation for another project or another action does not carry over.
  expect(projectAction("delete", archived, false, { fingerprint: live.fingerprint, action: "delete" }).kind).toBe("confirm");
  expect(projectAction("delete", archived, false, { fingerprint: archived.fingerprint, action: "archive" }).kind).toBe("confirm");
  expect(projectAction("delete", archived, false, first.confirmation)).toEqual({ kind: "edit", change: { kind: "delete" }, confirmation: undefined });
  expect(actionLabels(live, undefined)).toEqual({ pin: "[P] Pin", archive: "[X] Archive", delete: "[Del] Delete" });
  expect(actionLabels(archived, asked.confirmation)).toMatchObject({ archive: "[X] Unarchive" });
  expect(actionLabels(live, asked.confirmation).archive).toBe("[X] Confirm");
});

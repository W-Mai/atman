import { hubSorts } from "./project-hub-model.ts";
import type { ProjectSort } from "./project-directory.ts";

/**
 * The sort of one project's Sessions in the left rail: one full-row choice, not three buttons. The terminal keeps a project's
 * sort in one control as well (project_panel.rs:224 `Sort S` opens a single select of Newest first / Oldest first / Name A–Z),
 * and draws no sort row for a project with a single Session. A native select gives keyboard (arrows, type-ahead) and mouse.
 */
export function sortControl(project: { root: string; label: string }, current: ProjectSort, choose: (sort: ProjectSort) => void,
  loading: boolean): HTMLElement {
  const row = document.createElement("label");
  row.className = "project-session-sort";
  row.dataset.hint = "Sort this project's Sessions";
  const caption = document.createElement("span");
  caption.className = "sort-caption";
  caption.textContent = "Sort";
  const select = document.createElement("select");
  select.dataset.project = project.root;
  select.dataset.action = "sort-sessions";
  select.setAttribute("aria-label", `Sort Sessions in ${project.label}`);
  for (const { value, label } of hubSorts) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    select.append(option);
  }
  select.value = current;
  select.addEventListener("change", () => choose(select.value as ProjectSort));
  row.append(caption, select);
  if (loading) {
    const spinner = document.createElement("span");
    spinner.className = "loading-mark";
    spinner.setAttribute("role", "status");
    spinner.setAttribute("aria-label", "Loading Sessions");
    row.append(spinner);
  }
  return row;
}

// Entries point at the original control. Views, device grants and disabled states determine availability.
export const commands = {
  "new-session": ["New Session", "Session"],
  "name-session": ["Generate Session Name", "Session"],
  "delete-session": ["Delete a Session", "Session"],
  "delete-old-session": ["Delete Original Session History", "Session"],
  "rename-session": ["Rename Session", "Session"],
  "move-session": ["Move Session to Project", "Session"],
  memory: ["Browse Knowledge", "Session"],
  mcp: ["MCP Servers", "Session"],
  "co-author": ["Commit Co-author", "Settings"],
  "prompt-suggestion": ["Prompt Suggestions", "Settings"],
  formula: ["Formula Rendering", "Settings"],
  storage: ["Project Storage", "Settings"],
  models: ["Manage Models", "Settings"],
  providers: ["Manage Providers", "Settings"],
  media: ["Media Generation", "Settings"],
  aliases: ["Manage Aliases", "Settings"],
  sessions: ["Switch Session", "Navigation"],
  projects: ["Find a Project", "Navigation", "Ctrl L"],
  "next-window": ["Next Window", "Navigation", "Ctrl Tab"],
  "previous-window": ["Previous Window", "Navigation", "Ctrl Shift Tab"],
  "project-sidebar": ["Toggle Project Sidebar", "Navigation"],
  flows: ["Flow Hub", "Navigation"],
  overview: ["Overview", "Navigation"],
  terminals: ["Terminals", "Session"],
  activity: ["Activity", "Navigation", "Ctrl ]"],
  cancel: ["Stop Current Turn", "Session", "Ctrl X"],
  recover: ["Recover Interrupted Turn", "Session"],
  suggest: ["Suggest a Reusable Flow", "Session"],
  compact: ["Compact Context", "Session"],
  goal: ["Manage Goal", "Session", "Ctrl Y"],
  history: ["Search History", "Session", "Ctrl K"],
  "question refresh": ["Refresh Question Reference", "Quick Ask"],
  "question keep": ["Keep as a Flow", "Quick Ask"],
  "question stop": ["Stop Question Response", "Quick Ask"],
  "question discard": ["Discard Temporary Question", "Quick Ask"],
  quickask: ["Quick Ask", "Session"],
  revert: ["Revert to a User Turn", "Session"],
  branches: ["Conversation Branches", "Session"],
  fork: ["Fork Session", "Session"],
  model: ["Switch Model", "Composer"],
  reasoning: ["Reasoning Level", "Composer"],
  mode: ["Permissions", "Composer"],
  "mode-theme": ["Permission Label Theme", "Composer"],
  escalation: ["Eager Escalation", "Composer"],
  quote: ["Edit Quote", "Composer"],
  yank: ["Select and Copy a Message", "Copy"],
  "copy last-message": ["Copy Last Assistant Message", "Copy"],
  "copy last-tool": ["Copy Last Tool Output", "Copy"],
  "new-project": ["New Project", "Project"],
  "all-projects": ["All Projects", "Navigation"],
  workspace: ["Flow Workspace", "Project"],
  worktrees: ["Worktrees", "Project"],
  previews: ["Project Previews", "Project"],
  inbox: ["Inbox History", "Session"],
  links: ["Links", "Session"],
  atman: ["Management Session", "Session"],
  watchers: ["Watchers", "Session"],
  hosts: ["Manage Hosts", "Workbench"],
  settings: ["Settings", "Workbench"],
  devices: ["Devices", "Workbench"],
  keybindings: ["Keybindings", "Workbench", "F1"],
} as const;

export const nativeCommands = new Set([
  ...Object.keys(commands), "revert", "question", "name-session", "move-session", "delete-session", "delete-old-session",
  "storage", "formula", "prompt-suggestion", "co-author", "compact", "providers", "aliases", "models", "mode-theme", "suggest",
]);
export type CommandId = keyof typeof commands;
export type Command = { id: CommandId; control: HTMLButtonElement; label: string; group: string; shortcut: string };
export function collectCommands(shell: HTMLElement): Command[] {
  const unique = new Map<CommandId, Command>();
  for (const control of shell.querySelectorAll<HTMLButtonElement>("button[data-command]")) {
    const id = control.dataset.command as CommandId;
    if (!Object.hasOwn(commands, id) || unique.has(id) || !usable(shell, control)) continue;
    const [label, group, shortcut = ""] = commands[id];
    unique.set(id, { id, label, group, shortcut, control });
  }
  return [...unique.values()];
}
export function usable(shell: HTMLElement, control: HTMLButtonElement): boolean {
  if (!shell.contains(control) || control.disabled || control.getAttribute("aria-disabled") === "true" ||
      control.closest("dialog, [hidden], [inert]")) return false;
  const window = control.closest(".flow-window");
  if (window && !window.classList.contains("active")) return false;
  const pane = control.closest(".transcript");
  return !pane || !!pane.closest("[data-active-pane]");
}

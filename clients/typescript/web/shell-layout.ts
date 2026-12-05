/**
 * Shell breakpoints in terminal columns. One column is 0.6em of the 13px monospace font, 7.8px.
 * `shell.css` and `app.css` repeat the pixel values in their media queries; test/shell-layout.test.ts keeps them equal.
 */
export const columnPx = 7.8;
export const panelColumns = 120;
export const railColumns = 80;
export const panelBreakpoint = Math.round(panelColumns * columnPx);
export const railBreakpoint = Math.round(railColumns * columnPx);

export type ShellLayout = {
  /** "docked": right panel beside the conversation. "tabs": panel behind text tabs above the conversation. */
  panel: "docked" | "tabs";
  /** "docked": rail beside the conversation. "drawer": rail slides over it. */
  rail: "docked" | "drawer";
};

export function shellLayout(widthPx: number): ShellLayout {
  return {
    panel: widthPx < panelBreakpoint ? "tabs" : "docked",
    rail: widthPx < railBreakpoint ? "drawer" : "docked",
  };
}

export const mediaRailDrawer = `(width < ${railBreakpoint}px)`;
export const mediaPanelTabs = `(width < ${panelBreakpoint}px)`;
export const mediaPanelDocked = `(min-width: ${panelBreakpoint}px)`;

export type ConnectionTone = "ok" | "warn" | "bad";

/** Header connection text to a colour and a text mark. Unknown text is a warning, never a success. */
export function connectionTone(text: string): { tone: ConnectionTone; mark: string } {
  const value = text.trim().toLowerCase();
  if (value === "connected") return { tone: "ok", mark: "[x]" };
  if (value === "disconnected" || value === "") return { tone: "bad", mark: "[ ]" };
  return { tone: "warn", mark: "◐" };
}

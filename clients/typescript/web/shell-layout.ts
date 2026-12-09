/**
 * Shell breakpoints in terminal columns. One column is 0.6em of the 13px monospace font, 7.8px.
 * `shell.css` and `app.css` repeat the pixel values in their media queries; test/shell-layout.test.ts keeps them equal.
 */
export const columnPx = 7.8;
export const panelColumns = 120;
/** The rail is docked from 120 columns, as in the terminal (layout.rs SIDEBAR_MIN_TOTAL_WIDTH); below that it is a drawer. */
export const railColumns = 120;
/** Phones: the header gives up its brand chip and goal line. */
export const phoneColumns = 80;
/** Flows and Settings carry words from 164 columns (1279 px). Palette and Disconnect never do: the Session title keeps the room. */
export const labelColumns = 164;
export const labelBreakpoint = Math.round(labelColumns * columnPx);
export const phoneBreakpoint = Math.round(phoneColumns * columnPx);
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
  if (value === "read only") return { tone: "ok", mark: "⊘" };
  if (value === "disconnected" || value === "") return { tone: "bad", mark: "[ ]" };
  // The terminal's lost-source header: ⚠ in the warning colour (status.rs:88).
  if (value === "offline") return { tone: "warn", mark: "⚠" };
  return { tone: "warn", mark: "◐" };
}

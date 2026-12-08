/** What the page-level Esc does, in order. Pure so the order can be tested; Workbench.svelte carries it out. */
export type EscapeAction = "pass" | "close-projects" | "close-map" | "close-page" | "cancel-turn" | "close-pane";

export interface EscapeState {
  /** An approval review is shown and the owner can decide: ApprovalReview owns the key. */
  reviewOwnsKey: boolean;
  /** Focus is in a text field other than the message box (rail search, filters, form fields). */
  ownField: boolean;
  projectsOpen: boolean;
  mapOpen: boolean;
  inHub: boolean;
  /** Compact layout: the right panel is a full-width page. */
  compact: boolean;
  overviewOpen: boolean;
  canCancel: boolean;
  /** Focus is inside the docked right rail. */
  inRail: boolean;
}

/**
 * Esc table. A shown approval review denies all and stops the turn (key_handler.rs:1069 approval keys).
 * Compact layout: the right panel is a page, and Esc closes it before anything else without touching the turn
 * (focus_rail.rs:65 page_open() is true only when compact, :449 Escape maps to Action::Back, :340 Back closes;
 * event_loop.rs:986 runs focus_page_event before the key handler).
 * Docked: the rail is not a page and Esc never closes it in the terminal, so a running turn stops first
 * (key_handler.rs:1448); the web closes the pane only when focus is inside it, never from the message box.
 * A text field other than the message box keeps its own Esc: it never denies, stops or closes the pane.
 */
export function escapeAction(s: EscapeState): EscapeAction {
  if (s.reviewOwnsKey && !s.ownField) return "pass";
  if (s.ownField && !s.projectsOpen && !(s.mapOpen && s.inHub)) return "pass";
  if (s.projectsOpen) return "close-projects";
  if (s.mapOpen && s.inHub) return "close-map";
  if (s.overviewOpen && s.compact) return "close-page";
  if (s.canCancel && !s.mapOpen) return "cancel-turn";
  if (s.overviewOpen && s.inRail) return "close-pane";
  if (s.mapOpen) return "close-map";
  return "pass";
}

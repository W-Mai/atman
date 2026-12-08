import { expect, test } from "bun:test";
import { escapeAction, type EscapeState } from "../web/escape-action.ts";

const idle: EscapeState = {
  reviewOwnsKey: false, ownField: false, projectsOpen: false, mapOpen: false, inHub: false,
  compact: false, overviewOpen: false, canCancel: false, inRail: false,
};
const act = (change: Partial<EscapeState>) => escapeAction({ ...idle, ...change });

test("compact page: Esc closes the page first and does not cancel the running turn", () => {
  expect(act({ compact: true, overviewOpen: true, canCancel: true })).toBe("close-page");
  expect(act({ compact: true, overviewOpen: true })).toBe("close-page");
});

test("docked rail: a running turn stops first, the pane closes only with focus inside it", () => {
  expect(act({ overviewOpen: true, canCancel: true })).toBe("cancel-turn");
  expect(act({ overviewOpen: true, canCancel: true, inRail: true })).toBe("cancel-turn");
  expect(act({ overviewOpen: true, inRail: true })).toBe("close-pane");
  expect(act({ overviewOpen: true })).toBe("pass"); // the message box with nothing running
  expect(act({})).toBe("pass");
});

test("compact layout with the page closed behaves like the docked rail", () => {
  expect(act({ compact: true, canCancel: true })).toBe("cancel-turn");
});

test("the project drawer and the hub close before the page and the turn", () => {
  expect(act({ projectsOpen: true, compact: true, overviewOpen: true, canCancel: true })).toBe("close-projects");
  expect(act({ mapOpen: true, inHub: true, canCancel: true })).toBe("close-map");
  expect(act({ mapOpen: true, canCancel: true })).toBe("close-map");
});

test("a text field other than the message box and a shown review keep their own Esc", () => {
  expect(act({ ownField: true, compact: true, overviewOpen: true, canCancel: true })).toBe("pass");
  expect(act({ ownField: true, projectsOpen: true })).toBe("close-projects");
  expect(act({ reviewOwnsKey: true, canCancel: true })).toBe("pass");
  expect(act({ reviewOwnsKey: true, ownField: true, canCancel: true })).toBe("pass");
});

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { decisionQuiet, focusQuietMs, keyQuietMs } from "../web/approval-focus.ts";

const clock = () => { let t = 10_000; return { now: () => t, tick: (ms: number) => { t += ms; } }; };

test("the review takes the focus only when the message box was not edited in the last 2 seconds", () => {
  const c = clock();
  const quiet = decisionQuiet(c.now);
  expect(quiet.mayFocus()).toBe(true); // never edited
  quiet.edited();
  expect(quiet.mayFocus()).toBe(false);
  c.tick(focusQuietMs - 1);
  expect(quiet.mayFocus()).toBe(false);
  c.tick(1);
  expect(quiet.mayFocus()).toBe(true);
  quiet.edited(); // typing again restarts the wait
  c.tick(1500);
  quiet.edited();
  c.tick(1500);
  expect(quiet.mayFocus()).toBe(false);
});

test("a decision key is ignored for 700 ms after the review opened, and counts after that", () => {
  const c = clock();
  const quiet = decisionQuiet(c.now);
  const opening = quiet.opened();
  expect(opening.keyReady()).toBe(false);
  c.tick(keyQuietMs - 1);
  expect(opening.keyReady()).toBe(false);
  c.tick(1);
  expect(opening.keyReady()).toBe(true);
  // A review that opens later has its own wait.
  expect(quiet.opened().keyReady()).toBe(false);
});

test("the review and the message box wire the guard; Esc and button clicks are not delayed", () => {
  const review = readFileSync(new URL("../web/ApprovalReview.svelte", import.meta.url), "utf8");
  expect(review).toContain("if (!typing && quiet.mayFocus()) heading?.focus");
  expect(review).toContain('if (key !== "cancel" && !opening.keyReady()) return;');
  expect(review).toContain("onclick={allow}");
  expect(review).toContain('onclick={() => decide("deny")}');
  expect(readFileSync(new URL("../web/ConsoleComposer.svelte", import.meta.url), "utf8")).toContain("quiet.edited();");
});

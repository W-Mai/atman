import { expect, test } from "bun:test";
import { goalLine } from "../web/goal-line.ts";

test("the goal line folds white space and keeps every letter", () => {
  expect(goalLine("Ship the session list,\n  assess   progress")).toBe("Ship the session list, assess progress");
  expect(goalLine("  sss  ")).toBe("sss");
  expect(goalLine(undefined)).toBe("");
});

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { decodeDto } from "../src/index.ts";

const entry = { fingerprint: "0123456789abcdef", display_name: "p", project_root: "/p", pinned: false, archived: false, last_opened: "2026-12-08T00:00:00Z" };
const session = { id: "0198a1b2-0000-7000-8000-000000000001", kind: "native", title: "t", available: true };

test("the generated decoders accept the path check, the storage scope and the goal, and an older host without them", () => {
  const sent = decodeDto("ProjectListEntry", { ...entry, path_available: false, storage_scope: "local" });
  expect(sent).toMatchObject({ path_available: false, storage_scope: "local" });
  expect(decodeDto("ProjectListEntry", entry)).toMatchObject({ project_root: "/p" });
  expect(decodeDto("ProjectSessionEntry", { ...session, goal: "Ship the release" })).toMatchObject({ goal: "Ship the release" });
  expect(decodeDto("ProjectSessionEntry", session)).toMatchObject({ title: "t" });
  expect(() => decodeDto("ProjectListEntry", { ...entry, storage_scope: "elsewhere" })).toThrow();
});

test("the workspace hands the goal of a directory row to the hub, from the row or the project's listing", () => {
  const source = readFileSync(new URL("../web/workspace.ts", import.meta.url), "utf8");
  expect(source).toContain("const goals = new Map(group.preview.flatMap((row) => row.goal");
  expect(source).toContain("const goal = row.goal ?? goals.get(row.id);");
  expect(source).toContain("...(goal ? { goal } : {}),");
});

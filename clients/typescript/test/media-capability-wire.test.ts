import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");

test("the media tile is offered only when the daemon has flow.media and the token is an operator's", () => {
  const workspace = read("workspace.ts");
  // The flag comes from the negotiated method list, with the same revision rule as the others.
  expect(workspace).toContain('mediaSupported = available("flow.media");');
  expect(workspace).toContain("media: mediaSupported,");
  // The reader is installed only with the flag, the operator options and a verified page.
  expect(read("conversation.ts")).toContain("...(options.operator && options.media && verified ? { media:");
  // A paired device never reads media: the daemon refuses every device scope.
  expect(read("device-workspace.ts")).not.toContain("flow.media");
});

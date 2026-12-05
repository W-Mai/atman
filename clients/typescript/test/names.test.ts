import { expect, test } from "bun:test";
import { labelWithId, Names, sessionTitle, shortId, usableFlows } from "../web/names.ts";
import { expiryAfter, expiryPresets, presetFor } from "../web/expiry.ts";
import { nextRow } from "../web/pick-keys.ts";

const id = (n: number) => "aaaaaaaa-aaaa-4aaa-8aaa-" + n.toString(16).padStart(12, "0");

test("a name comes first and the short id follows; an unknown name leaves the short id", () => {
  expect(shortId(id(255))).toBe("000000ff");
  expect(labelWithId("  Fix   the build ", id(255))).toBe("Fix the build · 000000ff");
  expect(labelWithId(undefined, id(255))).toBe("000000ff");
  expect(sessionTitle({ title: " ", goal: "Ship it" })).toBe("Ship it");
  expect(sessionTitle({})).toBeUndefined();
});

test("only registered, open, unarchived Flows can be picked", () => {
  const row = (extra: object) => ({ archived: false, loaded: true, flow: { session_id: id(1), instance_id: id(2) }, ...extra }) as never;
  expect(usableFlows([row({}), row({ archived: true }), row({ historical: true }), row({ unavailable: "gone" })])).toHaveLength(1);
});

test("labels use names the host returned and fall back to short ids", async () => {
  const api = {
    listSessions: async () => [{ id: id(1), title: "Release" }],
    session: () => ({ flows: async () => ({ result: { instances: [{ archived: false, loaded: true, entry: "agent", flow: { session_id: id(1), instance_id: id(2) } }], next: null } }) }),
  } as never;
  const names = new Names(api);
  expect((await names.find("rel")).map(row => row.title)).toEqual(["Release"]);
  expect(names.sessionLabel(id(1))).toBe("Release");
  expect(names.sessionLabel(id(9))).toBe("Session 00000009");
  const page = await names.flowsOf(id(1));
  expect(page.rows).toHaveLength(1);
  expect(names.flowLabel({ session_id: id(1), instance_id: id(2) })).toBe("Release · agent");
  expect(names.flowLabel({ session_id: id(1), instance_id: id(3) })).toBe("Release · 00000003");
  expect(new Names(undefined).enabled).toBe(false);
});

test("expiry presets give an RFC 3339 time after now, or empty for no expiry", () => {
  const now = new Date("2026-12-05T10:00:00.000Z");
  expect(expiryAfter(0, now)).toBe("");
  expect(expiryAfter(expiryPresets[2].ms, now)).toBe("2026-12-06T10:00:00.000Z");
  expect(presetFor("")?.label).toBe("No expiry");
  expect(presetFor("2026-12-06T10:00:00.000Z")).toBeUndefined();
});

test("list keys move one row and stop at the ends", () => {
  expect(nextRow("ArrowDown", 0, 3)).toBe(1);
  expect(nextRow("ArrowDown", 2, 3)).toBe(2);
  expect(nextRow("ArrowUp", 0, 3)).toBe(0);
  expect(nextRow("End", 0, 3)).toBe(2);
  expect(nextRow("x", 0, 3)).toBeUndefined();
  expect(nextRow("ArrowDown", -1, 0)).toBeUndefined();
});

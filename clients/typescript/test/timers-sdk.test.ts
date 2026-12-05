import { expect, test } from "bun:test";
import { AtmanClient, contract, HttpClient, methods } from "../src/index.ts";
import type { Fetch, FlowSource } from "../src/index.ts";

const flow: FlowSource = {
  session_id: "11111111-1111-1111-1111-111111111111",
  instance_id: "22222222-2222-2222-2222-222222222222",
};
const timer = "33333333-3333-3333-3333-333333333333";
const other = "44444444-4444-4444-4444-444444444444";
const catalog = () => ({
  ...contract, host_generation: "fixture-host",
  methods: Object.fromEntries(Object.values(methods).map((method) => [method.name, {
    revision: method.revision, request_schema: method.request_schema, response_schema: method.response_schema,
  }])),
});
interface Rpc { id: string; method: string; params: Record<string, unknown> }

function client(handler: (request: Rpc) => unknown) {
  const fetch: Fetch = async (_url, init) => {
    const request = JSON.parse(String(init?.body)) as Rpc;
    return Response.json({ jsonrpc: "2.0", id: request.id, result: request.method === "capabilities" ? catalog() : handler(request) });
  };
  return new AtmanClient(new HttpClient({ endpoint: "http://127.0.0.1:1234/", token: "t", contract, fetch }))
    .session(flow.session_id).flow(flow.instance_id);
}
const row = (id: string, status: "scheduled" | "fired" | "cancelled") => ({
  id, status, scheduled_at: "2026-01-01T00:00:00Z", due_at: "2026-01-01T01:00:00Z", label: "deploy",
});
const cursor = { journal_id: flow.instance_id, sequence: 4, digest: "a".repeat(64) };

test("timers are read for the Flow and a page that disagrees with itself is refused", async () => {
  const good = client((rpc) => {
    expect(rpc.method).toBe("flow.timers");
    expect(rpc.params).toEqual({ flow });
    return { flow, total: 2, timers: [row(timer, "scheduled"), row(other, "fired")] };
  });
  expect((await good.timers()).timers).toHaveLength(2);
  const foreign = client(() => ({ flow: { ...flow, instance_id: other }, total: 0, timers: [] }));
  await expect(foreign.timers()).rejects.toThrow();
  const duplicated = client(() => ({ flow, total: 2, timers: [row(timer, "scheduled"), row(timer, "fired")] }));
  await expect(duplicated.timers()).rejects.toThrow();
  const overfull = client(() => ({ flow, total: 1, timers: [row(timer, "scheduled"), row(other, "fired")] }));
  await expect(overfull.timers()).rejects.toThrow();
});

test("a cancellation is bound to the timer and the Flow it was sent for", async () => {
  const good = client((rpc) => {
    expect(rpc.method).toBe("flow.cancel_timer");
    expect(rpc.params).toEqual({ flow, id: timer });
    return { flow, id: timer, receipt: cursor };
  });
  expect((await good.cancelTimer(timer)).id).toBe(timer);
  await expect(client(() => ({ flow, id: other, receipt: cursor })).cancelTimer(timer)).rejects.toThrow();
  await expect(client(() => ({ flow, id: timer, receipt: { ...cursor, journal_id: other } })).cancelTimer(timer)).rejects.toThrow();
  await expect(good.cancelTimer("not-an-id")).rejects.toThrow();
});

test("a terminal stop answers with its outcome and only for the task asked", async () => {
  const stopping = client((rpc) => {
    expect(rpc.method).toBe("flow.terminal_stop");
    expect(rpc.params).toEqual({ flow, task: timer });
    return { flow, task: timer, outcome: "stopping" };
  });
  expect(await stopping.stopTerminal(timer)).toBe("stopping");
  await expect(client(() => ({ flow, task: other, outcome: "stopping" })).stopTerminal(timer)).rejects.toThrow();
  await expect(client(() => ({ flow, task: timer, outcome: "typing" })).stopTerminal(timer)).rejects.toThrow();
  // There is no way to type into a terminal from the SDK.
  expect(Object.getOwnPropertyNames(Object.getPrototypeOf(stopping)).some(name => /terminal/i.test(name) && /input|send|write|type/i.test(name))).toBe(false);
  expect(Object.keys(methods).some(name => name.includes("terminal_input"))).toBe(false);
});

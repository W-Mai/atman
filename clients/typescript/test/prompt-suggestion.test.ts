import { afterEach, describe, expect, test } from "bun:test";
import { Window } from "happy-dom";
import { AtmanClient, ClientError, HttpClient, contract, methods } from "../src/index.ts";
import type { Dtos } from "../src/index.ts";
import {
  createPromptSuggestionController,
  evaluatePromptSuggestionKey,
  hasCompletedExchange,
  promptSuggestionsEnabled,
  setPromptSuggestionDisplay,
  setPromptSuggestionHostSync,
  syncPromptSuggestionFromHost,
} from "../web/prompt-suggestion-display.ts";

const sessionId = "0194f2c1-0000-7000-8000-000000000001";
const instanceId = "0194f2c1-0000-7000-8000-000000000002";
const branchId = "0194f2c1-0000-7000-8000-000000000003";
const questionId = "0194f2c1-0000-7000-8000-000000000004";
const requestId = "0194f2c1-0000-7000-8000-000000000005";
const ownerGen = "0194f2c1-0000-7000-8000-000000000006";
const hostGen = "0194f2c1-0000-7000-8000-000000000007";
const digest = "a".repeat(64);

function mockRpc(handler: (method: string, params: unknown) => unknown): AtmanClient {
  const transport = new HttpClient({
    endpoint: "http://127.0.0.1:1/",
    token: "test-token",
    contract,
    fetch: async (_url, init) => {
      const body = JSON.parse(String(init?.body ?? "{}")) as { id: number; method: string; params: unknown };
      const result = body.method === methods.capabilities.name
        ? {
            protocol_revision: contract.protocol_revision,
            schema_revision: contract.schema_revision,
            host_generation: hostGen,
            methods: Object.fromEntries(
              Object.entries(methods).map(([name, def]) => [
                name,
                {
                  revision: def.revision,
                  features: [],
                  request_schema: def.request_schema,
                  response_schema: def.response_schema,
                },
              ]),
            ),
          }
        : handler(body.method, body.params);
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: body.id, result }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    },
  });
  return new AtmanClient(transport);
}

describe("prompt suggestion controller and SDK facade", () => {
  afterEach(() => {
    setPromptSuggestionHostSync(undefined);
    syncPromptSuggestionFromHost(true);
  });

  test("only focused views request suggestions, focus loss aborts, dismiss sticks per head, and toggle syncs", async () => {
    const win = new Window({ url: "http://localhost/" });
    const prevWindow = globalThis.window;
    const prevDocument = globalThis.document;
    const prevStorage = globalThis.localStorage;
    Object.assign(globalThis, { window: win, document: win.document, localStorage: win.localStorage });
    try {
      let changes = 0;
      const controller = createPromptSuggestionController(() => {
        // Touching the returned const inside onChange reproduces the TDZ crash if subscribe fires synchronously during construction.
        void controller.visible("head-1");
        changes++;
      }, 0);
      expect(changes).toBe(0);
      let calls = 0;
      let aborted = false;

      // Unfocused key=undefined triggers zero fetches.
      controller.sync(undefined, async () => { calls++; return "never"; });
      expect(calls).toBe(0);
      expect(controller.visible(undefined)).toBeUndefined();

      // Losing focus while a request is in flight aborts it cleanly.
      controller.sync("head-1", (signal) => new Promise((_resolve, reject) => {
        calls++;
        signal.addEventListener("abort", () => { aborted = true; reject(new DOMException("aborted", "AbortError")); });
      }));
      expect(calls).toBe(1);
      controller.sync(undefined, async () => "never");
      expect(aborted).toBe(true);

      // Focused key resolves once and stays cached.
      controller.sync("head-1", async () => { calls++; return "跑一下测试看下"; });
      await Promise.resolve();
      await Promise.resolve();
      expect(calls).toBe(2);
      expect(controller.visible("head-1")).toBe("跑一下测试看下");
      expect(controller.visible("head-2")).toBeUndefined();

      // Re-syncing same key uses cache without re-fetching.
      controller.sync("head-1", async () => { calls++; return "different"; });
      expect(calls).toBe(2);
      expect(changes).toBeGreaterThan(0);

      // Escape dismisses for this head without triggering a re-fetch.
      expect(controller.dismiss("head-1")).toBe(true);
      expect(controller.visible("head-1")).toBeUndefined();
      controller.sync("head-1", async () => { calls++; return "again"; });
      expect(calls).toBe(2);

      // Next turn head fetches fresh suggestion.
      controller.sync("head-2", async () => { calls++; return "提交吧"; });
      await Promise.resolve();
      await Promise.resolve();
      expect(calls).toBe(3);
      expect(controller.visible("head-2")).toBe("提交吧");

      // Disabling hides immediately and invokes host sync callback.
      const synced: boolean[] = [];
      setPromptSuggestionHostSync((enabled) => synced.push(enabled));
      setPromptSuggestionDisplay(false);
      expect(synced).toEqual([false]);
      expect(controller.visible("head-2")).toBeUndefined();

      setPromptSuggestionDisplay(true);
      expect(synced).toEqual([false, true]);
      expect(controller.visible("head-2")).toBe("提交吧");

      controller.dispose();
    } finally {
      Object.assign(globalThis, { window: prevWindow, document: prevDocument, localStorage: prevStorage });
    }
  });

  test("hasCompletedExchange requires at least one user turn followed by an assistant reply", () => {
    const turn = "0194f2c1-0000-7000-8000-000000000009";
    const userItem: Dtos["ConversationItem"] = {
      id: { commit: 1, fact: 1, item: 0, message: 0 },
      body: { kind: "message", role: "user", turn, parts: [{ kind: "text", text: "hi" }] },
    };
    const assistantItem: Dtos["ConversationItem"] = {
      id: { commit: 2, fact: 1, item: 0, message: 0 },
      body: { kind: "message", role: "assistant", turn, parts: [{ kind: "text", text: "done" }] },
    };
    expect(hasCompletedExchange([])).toBe(false);
    expect(hasCompletedExchange([userItem])).toBe(false);
    expect(hasCompletedExchange([userItem, assistantItem])).toBe(true);
  });

  test("SDK validates flow, question, and settings prompt suggestion responses", async () => {
    const client = mockRpc((method) => {
      if (method === "flow.prompt_suggestion") {
        return {
          flow: { session_id: sessionId, instance_id: instanceId },
          head: { branch: branchId, version: 3 },
          suggestion: "run the tests",
        };
      }
      if (method === "question.prompt_suggestion") {
        return {
          question: {
            identity: { source: { session_id: sessionId, instance_id: instanceId }, question_id: questionId, request_id: requestId },
            owner_generation: ownerGen,
            host_generation: hostGen,
          },
          observed: { host_generation: hostGen, flow_id: questionId, sequence: 4, digest },
          suggestion: "what about mobile?",
        };
      }
      if (method === "settings.prompt_suggestion") return { enabled: true };
      if (method === "settings.prompt_suggestion.set") return { enabled: false };
      throw new Error(`unexpected ${method}`);
    });

    const flow = client.session(sessionId).flow(instanceId);
    const { result: flowReply } = await flow.promptSuggestion({ branch: branchId, version: 3 });
    expect(flowReply.suggestion).toBe("run the tests");

    const { result: qReply } = await flow.questionPromptSuggestion({
      question_id: questionId,
      request_id: requestId,
      owner_generation: ownerGen,
      host_generation: hostGen,
      observed: { host_generation: hostGen, flow_id: questionId, sequence: 4, digest },
    });
    expect(qReply.suggestion).toBe("what about mobile?");

    expect((await client.promptSuggestionSetting()).enabled).toBe(true);
    expect((await client.setPromptSuggestionSetting(false)).enabled).toBe(false);

    // Mismatched response head is rejected by facade validation.
    const badClient = mockRpc(() => ({
      flow: { session_id: sessionId, instance_id: instanceId },
      head: { branch: branchId, version: 99 },
      suggestion: "stale",
    }));
    await expect(
      badClient.session(sessionId).flow(instanceId).promptSuggestion({ branch: branchId, version: 3 }),
    ).rejects.toBeInstanceOf(ClientError);
  });

  test("evaluatePromptSuggestionKey gates on execution idle, inactive goal, no open interaction, and settled composer", () => {
    const turn = "0194f2c1-0000-7000-8000-000000000009";
    const flow = { session_id: sessionId, instance_id: instanceId };
    const head = { branch: branchId, version: 2 };
    const cursor = { journal_id: instanceId, sequence: 4, digest };
    const items: Dtos["ConversationItem"][] = [
      { id: { commit: 1, fact: 1, item: 0, message: 0 }, body: { kind: "message", role: "user", turn, parts: [{ kind: "text", text: "hi" }] } },
      { id: { commit: 2, fact: 1, item: 0, message: 0 }, body: { kind: "message", role: "assistant", turn, parts: [{ kind: "text", text: "hello" }] } },
    ];
    const page: Dtos["ConversationPage"] = {
      flow,
      head,
      source: { flow, branch: branchId, cursor },
      items,
      trailing_bytes: 0,
    };
    const idleExecution: Dtos["FlowExecutionResponse"] = {
      flow,
      cursor,
      revision: 1,
      loaded: true,
      paused: false,
      phase: "idle",
      allowed_actions: [],
    };
    const base = {
      enabled: true,
      hasConsole: true,
      aborted: false,
      verified: true,
      active: true,
      composerSettled: true,
      address: flow,
      page,
      items,
      draftBusy: false,
      draftPending: false,
      draftText: "",
      hasAttachments: false,
      hasLiveDraft: false,
      inboxTotal: 0,
      hasApprovalAttention: false,
      execution: idleExecution,
      requireExecution: true,
      goal: null,
      hasOpenInteraction: false,
    };

    const expectedKey = `${sessionId}/${instanceId}/${branchId}/2/4/${digest}`;
    expect(evaluatePromptSuggestionKey(base)).toBe(expectedKey);
    expect(evaluatePromptSuggestionKey({ ...base, composerSettled: false })).toBeUndefined();
    expect(evaluatePromptSuggestionKey({ ...base, execution: undefined })).toBeUndefined();
    expect(evaluatePromptSuggestionKey({ ...base, execution: { ...idleExecution, phase: "running" } })).toBeUndefined();
    expect(evaluatePromptSuggestionKey({
      ...base,
      goal: { id: "g1", objective: { text: "ship", truncated: false }, revision: 1, status: "active" },
    })).toBeUndefined();
    expect(evaluatePromptSuggestionKey({
      ...base,
      goal: { id: "g1", objective: { text: "ship", truncated: false }, revision: 1, status: "paused" },
    })).toBe(expectedKey);
    expect(evaluatePromptSuggestionKey({ ...base, hasOpenInteraction: true })).toBeUndefined();
  });

  test("cold-flow eligibility prevents pre-ready/busy null dead-cache and recovers cleanly when composer and execution settle", async () => {
    const win = new Window({ url: "http://localhost/" });
    const prevWindow = globalThis.window;
    const prevDocument = globalThis.document;
    const prevStorage = globalThis.localStorage;
    Object.assign(globalThis, { window: win, document: win.document, localStorage: win.localStorage });
    try {
      const turn = "0194f2c1-0000-7000-8000-000000000009";
      const flowAddr = { session_id: sessionId, instance_id: instanceId };
      const head = { branch: branchId, version: 3 };
      const cursor = { journal_id: instanceId, sequence: 5, digest };
      const items: Dtos["ConversationItem"][] = [
        { id: { commit: 1, fact: 1, item: 0, message: 0 }, body: { kind: "message", role: "user", turn, parts: [{ kind: "text", text: "check status" }] } },
        { id: { commit: 2, fact: 1, item: 0, message: 0 }, body: { kind: "message", role: "assistant", turn, parts: [{ kind: "text", text: "all green" }] } },
      ];
      const page: Dtos["ConversationPage"] = {
        flow: flowAddr,
        head,
        source: { flow: flowAddr, branch: branchId, cursor },
        items,
        trailing_bytes: 0,
      };
      let composerSettled = false;
      let execution: Dtos["FlowExecutionResponse"] | undefined = {
        flow: flowAddr,
        cursor,
        revision: 1,
        loaded: false,
        paused: false,
        phase: "running",
        allowed_actions: [],
      };
      let goal: Dtos["OverviewGoal"] | null = {
        id: "g1",
        objective: { text: "keep going", truncated: false },
        revision: 1,
        status: "active",
      };
      let openInteraction = true;
      let calls = 0;

      let hostEnabled = true;
      const unsubEnabled = promptSuggestionsEnabled.subscribe((value) => { hostEnabled = value; });
      try {
        const controller = createPromptSuggestionController(() => {}, 0);
        const sync = () => {
          const key = evaluatePromptSuggestionKey({
            enabled: true,
            hasConsole: true,
            aborted: false,
            verified: true,
            active: true,
            composerSettled,
            address: flowAddr,
            page,
            items,
            draftBusy: false,
            draftPending: false,
            draftText: "",
            hasAttachments: false,
            hasLiveDraft: false,
            inboxTotal: 0,
            hasApprovalAttention: false,
            execution,
            requireExecution: true,
            goal,
            hasOpenInteraction: openInteraction,
          });
          controller.sync(key, async () => {
            calls += 1;
            return calls === 1 && !hostEnabled ? null : "run the integration tests";
          });
          return key;
        };

        // Pre-ready composer + busy execution + active goal + open interaction -> zero RPC calls, no poisoned null cache.
        expect(sync()).toBeUndefined();
        await Promise.resolve();
        expect(calls).toBe(0);

        // Composer settles with host toggle off -> syncs store false, still zero RPC calls.
        composerSettled = true;
        syncPromptSuggestionFromHost(false);
        expect(hostEnabled).toBe(false);
        execution = { ...execution, phase: "idle", loaded: true };
        goal = { ...goal, status: "paused" };
        openInteraction = false;
        const eligibleKey = sync();
        expect(eligibleKey).toBeDefined();
        await Promise.resolve();
        expect(calls).toBe(0);
        expect(controller.visible(eligibleKey)).toBeUndefined();

        // Re-enabling host toggle triggers a clean fetch and renders the suggestion.
        syncPromptSuggestionFromHost(true);
        expect(hostEnabled).toBe(true);
        sync();
        await Promise.resolve();
        await Promise.resolve();
        expect(calls).toBe(1);
        expect(controller.visible(eligibleKey)).toBe("run the integration tests");

        // If an empty/null result was cached while disabled on host, re-enabling clears the empty cache so a fresh fetch runs.
        const secondController = createPromptSuggestionController(() => {}, 0);
        let secondCalls = 0;
        secondController.sync("cold-head", async () => {
          secondCalls += 1;
          return secondCalls === 1 ? null : "fresh after re-enable";
        });
        await Promise.resolve();
        await Promise.resolve();
        expect(secondCalls).toBe(1);
        expect(secondController.visible("cold-head")).toBeUndefined();
        syncPromptSuggestionFromHost(false);
        syncPromptSuggestionFromHost(true);
        secondController.sync("cold-head", async () => {
          secondCalls += 1;
          return "fresh after re-enable";
        });
        await Promise.resolve();
        await Promise.resolve();
        expect(secondCalls).toBe(2);
        expect(secondController.visible("cold-head")).toBe("fresh after re-enable");

        controller.dispose();
        secondController.dispose();
      } finally {
        unsubEnabled();
      }
    } finally {
      Object.assign(globalThis, { window: prevWindow, document: prevDocument, localStorage: prevStorage });
    }
  });
});

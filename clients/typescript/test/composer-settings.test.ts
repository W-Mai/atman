import { expect, test } from "bun:test";
import { RemoteError, type Dtos, type FlowClient } from "../src/index.ts";
import { filterModelRows, projectReasoning, type ConsoleSettings } from "../web/composer-settings.ts";
import { PreferenceEditor } from "../web/preference-editor.ts";

test("meter hits stay on the active model's scale, including the last of more than eight budgets", () => {
  const budgets = Array.from({ length: 10 }, (_, i) => ({ type: "budget_tokens" as const, tokens: (i + 1) * 512 }));
  const effective = budgets[9]!;
  const snapshot: Dtos["ComposerReasoningState"] = {
    available: true, configured: effective, effective,
    requested: { type: "effort", effort: "high" }, error: "Unsupported effort",
    choices: [{ type: "disabled" }, ...budgets.slice().reverse()],
  };
  const order = budgets.map((_, i) => budgets.length - i);
  for (const source of [snapshot, { ...snapshot, ordered_choices: order }]) {
    const meter = projectReasoning(source)!;
    expect(meter.stops).toEqual(budgets);
    expect(meter.targets.reduce((cells, hit) => cells + hit.cells, 0)).toBe(8);
    expect(meter.targets.at(-1)?.index).toBe(meter.selected);
    expect(meter.filled).toBe(8);
  }
  expect(projectReasoning({ ...snapshot, ordered_choices: [] })?.targets).toEqual([]);
});

test("an inherited peak shows its effective effort and special selections keep their own markers", () => {
  const high = { type: "effort", effort: "high" } as const;
  const source: Dtos["ComposerReasoningState"] = {
    available: true, choices: [high], configured: high, effective: high, requested: null, error: null,
  };
  const inherited = projectReasoning(source)!;
  expect([inherited.label, inherited.marker, inherited.filled]).toEqual(["Default · high", undefined, 8]);
  expect(projectReasoning({ ...source, requested: { type: "auto" } })?.marker).toBe("A");
  expect(projectReasoning({ ...source, requested: { type: "disabled" } })?.marker).toBe("⌀");
  expect(projectReasoning({ ...source, error: "Unavailable" })?.marker).toBe("!");
});

function preferenceHarness() {
  const controller = new AbortController();
  let changes = 0;
  let refreshes = 0;
  const settings: ConsoleSettings = {
    model: {
      status: "ready",
      key: "m1",
      model: "m1",
      provider: "openai-compatible",
      reasoning: { available: true, choices: [], configured: { type: "provider_default" }, effective: null, requested: null, error: null },
      context_budget: null,
    },
    origins: null,
    catalog: { truncated: false, rows: [] },
    trust_choices: { modes: [], escalations: [] },
    edit_revisions: { model: "rev-1", reasoning: "rev-1", trust_mode: "rev-1", escalation: "rev-1", eager_policy: "rev-1" },
  };
  return {
    controller,
    settings,
    stats: () => ({ changes, refreshes }),
    make(flow: {
      setComposerPreference: (req: Omit<Dtos["SetComposerPreferenceRequest"], "flow">) => Promise<{ result: Dtos["ComposerPreferenceResponse"] }>;
      composerPreferenceStatus?: (id: string) => Promise<{ result: Dtos["ComposerPreferenceResponse"] }>;
    }) {
      return new PreferenceEditor(
        { address: { session_id: "s", instance_id: "i" }, ...flow } as unknown as FlowClient,
        controller.signal,
        () => settings as never,
        () => { changes++; },
        async () => { refreshes++; },
      );
    },
  };
}

test("PreferenceEditor downgrades session_only on -32602 unknown field and unlocks on RemoteError", async () => {
  const h = preferenceHarness();
  const seen: boolean[] = [];
  const ed = h.make({
    async setComposerPreference(req) {
      seen.push("session_only" in req);
      if ("session_only" in req) throw new RemoteError(-32602, "unknown field `session_only`", null);
      return { result: { outcome: { status: "applied" } } as Dtos["ComposerPreferenceResponse"] };
    },
  });
  ed.edit("rev-1", { field: "model", key: "m2" });
  await Bun.sleep(10);
  expect(seen).toEqual([true, false]);
  expect(ed.view()).toMatchObject({ busy: false, unsettled: false, message: "Saved" });

  const edErr = h.make({
    async setComposerPreference() {
      throw new RemoteError(-32603, "Preference storage read-only", null);
    },
  });
  edErr.edit("rev-1", { field: "model", key: "m2" });
  await Bun.sleep(10);
  expect(edErr.view()).toMatchObject({ busy: false, unsettled: false, retryable: false, message: "Preference storage read-only" });
});

test("PreferenceEditor auto-polls pending outcome and supports discard()", async () => {
  const h = preferenceHarness();
  let polls = 0;
  const ed = h.make({
    async setComposerPreference() {
      return { result: { outcome: { status: "pending" } } as Dtos["ComposerPreferenceResponse"] };
    },
    async composerPreferenceStatus() {
      polls++;
      return { result: { outcome: { status: "applied" } } as Dtos["ComposerPreferenceResponse"] };
    },
  });
  ed.edit("rev-1", { field: "model", key: "m2" });
  await Bun.sleep(220);
  expect(polls).toBe(1);
  expect(ed.view()).toMatchObject({ busy: false, unsettled: false, message: "Saved" });
  expect(h.stats().refreshes).toBe(1);

  const edDiscard = h.make({
    async setComposerPreference() {
      return { result: { outcome: { status: "not_found" } } as Dtos["ComposerPreferenceResponse"] };
    },
  });
  edDiscard.edit("rev-1", { field: "model", key: "m2" });
  await Bun.sleep(10);
  expect(edDiscard.view().unsettled).toBe(true);
  edDiscard.discard();
  expect(edDiscard.view()).toMatchObject({ unsettled: false, retryable: false, message: "" });
});

test("filterModelRows matches multiple whitespace-separated tokens case-insensitively", () => {
  const rows = [
    { alias: false, key: "sonnet-4", model: "vendor/reasoning-model", provider: "anthropic" },
    { alias: true, key: "fast", model: "mini-model", provider: "openai-compatible" },
  ];
  expect(filterModelRows(rows, "")).toHaveLength(2);
  expect(filterModelRows(rows, "anthropic reasoning").map(r => r.key)).toEqual(["sonnet-4"]);
  expect(filterModelRows(rows, "OPENAI FAST").map(r => r.key)).toEqual(["fast"]);
  expect(filterModelRows(rows, "anthropic openai")).toEqual([]);
});

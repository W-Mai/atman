import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { AtmanClient, contract, HttpClient, methods } from "../src/index.ts";
import type { Dtos, Fetch, FlowSource } from "../src/index.ts";
import { afterRefusal, FIRST_FIELD, mediaDraft, mediaText, mediaTitle, savedNotice } from "../web/media-settings.ts";

const flow: FlowSource = {
  session_id: "11111111-1111-1111-1111-111111111111",
  instance_id: "22222222-2222-2222-2222-222222222222",
};
const scope = "a".repeat(64);
const revision = "b".repeat(64);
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

const field = (key: string, label: string, field_type: Dtos["MediaFieldType"], required = false): Dtos["MediaField"] =>
  ({ key, label, group: "Group", field_type, choices: field_type === "choice" ? ["mp3", "wav"] : [], required, default: null, help: "Help." });
const section = (kind: Dtos["MediaKind"], configured = false): Dtos["MediaSectionView"] => ({
  kind, configured, has_api_key: false, values: configured ? { model: "m" } : {},
  fields: [field("model", "Model", "text", true), field("format", "Format", "choice"), field("done_values", "Done values", "list"), field("max_concurrent", "Jobs at once", "number")],
});
const page = () => ({
  flow, scope, revision, problems: [], providers: ["gateway"], video_example: {},
  sections: [section("image"), section("audio"), section("video", true)],
});

test("media settings are read for the Flow and a page for another Flow or another order is refused", async () => {
  const good = client((rpc) => {
    expect(rpc.method).toBe("flow.media_settings");
    expect(rpc.params).toEqual({ flow });
    return page();
  });
  expect((await good.mediaSettings()).sections.map((s) => s.kind)).toEqual(["image", "audio", "video"]);
  const foreign = client(() => ({ ...page(), flow: { ...flow, instance_id: "44444444-4444-4444-4444-444444444444" } }));
  await expect(foreign.mediaSettings()).rejects.toThrow();
  const reordered = client(() => ({ ...page(), sections: [section("audio"), section("image"), section("video")] }));
  await expect(reordered.mediaSettings()).rejects.toThrow();
});

test("an edit carries the revision it was read at and its receipt must match the change", async () => {
  const change: Dtos["MediaChange"] = { action: "save", kind: "audio", values: { model: "tts" }, clear_api_key: false };
  const good = client((rpc) => {
    expect(rpc.method).toBe("flow.media_settings_edit");
    expect(rpc.params).toEqual({ flow, scope, revision, change });
    return { flow, scope, kind: "audio" };
  });
  expect((await good.editMediaSettings(scope, revision, change)).kind).toBe("audio");
  // A save that went through but would not start the tool here brings its warnings back.
  const warned = client(() => ({ flow, scope, kind: "audio", warnings: ["The audio tool will not start until this is fixed."] }));
  expect((await warned.editMediaSettings(scope, revision, change)).warnings).toEqual(["The audio tool will not start until this is fixed."]);
  expect((await good.editMediaSettings(scope, revision, change)).warnings).toBeUndefined();
  const wrong = client(() => ({ flow, scope, kind: "image" }));
  await expect(wrong.editMediaSettings(scope, revision, change)).rejects.toThrow();
  // A receipt for another configuration, or for another Flow, is refused too.
  const elsewhere = client(() => ({ flow, scope: "c".repeat(64), kind: "audio" }));
  await expect(elsewhere.editMediaSettings(scope, revision, change)).rejects.toThrow();
  const foreign = client(() => ({ flow: { ...flow, instance_id: "44444444-4444-4444-4444-444444444444" }, scope, kind: "audio" }));
  await expect(foreign.editMediaSettings(scope, revision, change)).rejects.toThrow();
});

test("a draft sends typed values, leaves empty fields out and names the field that cannot be sent", () => {
  const view = section("video");
  expect(mediaDraft(view, { model: " v ", format: "", done_values: "a, b,, c", max_concurrent: "3" }, false)).toEqual({
    action: "save", kind: "video", values: { model: "v", done_values: ["a", "b", "c"], max_concurrent: 3 }, clear_api_key: false,
  });
  expect(() => mediaDraft(view, { model: "" }, false)).toThrow("Enter model.");
  expect(() => mediaDraft(view, { model: "v", max_concurrent: "2.5" }, false)).toThrow("Jobs at once must be a whole number.");
  expect(() => mediaDraft(view, { model: "v", max_concurrent: "-1" }, false)).toThrow("whole number");
  expect(mediaDraft(view, { model: "v" }, true)).toMatchObject({ clear_api_key: true });
});

test("a draft sends fractions, negative steps, flags and key=value lines typed, and checks the host's range", () => {
  const ranged = (key: string, label: string, type: Dtos["MediaFieldType"], min?: number, max?: number): Dtos["MediaField"] =>
    ({ ...field(key, label, type), ...(min === undefined ? {} : { min }), ...(max === undefined ? {} : { max }) });
  const view: Dtos["MediaSectionView"] = {
    kind: "audio", configured: true, has_api_key: false, values: {},
    fields: [ranged("speed", "Speed", "float", 0.5, 2), ranged("pitch", "Pitch", "int", -12, 12), ranged("flag", "Flag", "bool"), ranged("extra", "Extra", "map"), ranged("count", "Count", "number", 0, 100)],
  };
  expect(mediaDraft(view, { speed: "1.25", pitch: "-12", flag: "off", extra: "a=1\n  b=\"x\" \n\n", count: "100" }, false)).toEqual({
    action: "save", kind: "audio", clear_api_key: false,
    values: { speed: 1.25, pitch: -12, flag: false, extra: ["a=1", "b=\"x\""], count: 100 },
  });
  expect(mediaDraft(view, { flag: "on" }, false)).toMatchObject({ values: { flag: true } });
  expect(mediaDraft(view, { flag: "" }, false)).toMatchObject({ values: {} });
  expect(() => mediaDraft(view, { speed: "2.01" }, false)).toThrow("Speed must be between 0.5 and 2.");
  expect(() => mediaDraft(view, { speed: "0.49" }, false)).toThrow("between");
  expect(() => mediaDraft(view, { speed: "fast" }, false)).toThrow("Speed must be a number.");
  expect(() => mediaDraft(view, { speed: "NaN" }, false)).toThrow("must be a number");
  expect(() => mediaDraft(view, { speed: "Infinity" }, false)).toThrow("must be a number");
  expect(() => mediaDraft(view, { pitch: "-13" }, false)).toThrow("Pitch must be between -12 and 12.");
  expect(() => mediaDraft(view, { pitch: "1.5" }, false)).toThrow("Pitch must be a whole number.");
  expect(() => mediaDraft(view, { count: "101" }, false)).toThrow("Count must be between 0 and 100.");
  expect(() => mediaDraft(view, { count: "-1" }, false)).toThrow("whole number");
  expect(() => mediaDraft(view, { flag: "maybe" }, false)).toThrow("Flag must be on or off.");
});

test("the video body is a text area, joined to one line on save, and the first field is focused whatever its element", () => {
  expect(FIRST_FIELD.split(",").map((part) => part.trim())).toEqual(["input", "select", "textarea"]);
  const source = readFileSync(new URL("../web/MediaSettings.svelte", import.meta.url), "utf8");
  expect(source).toMatch(/field\.key === "body"\}\s*<textarea/);
  expect(source).toContain("querySelector<HTMLElement>(FIRST_FIELD)");
  const video: Dtos["MediaSectionView"] = {
    kind: "video", configured: false, has_api_key: false, values: {},
    fields: [field("model", "Model", "text", true), field("body", "Request body", "text")],
  };
  const pasted = '{\n  "model": "{model}",\r\n  "input": {"prompt": "{prompt}"}\n}';
  const change = mediaDraft(video, { model: "m", body: pasted }, false);
  expect(change).toMatchObject({ values: { body: '{ "model": "{model}", "input": {"prompt": "{prompt}"} }' } });
  // Another text field keeps its text as it is.
  expect(mediaDraft(video, { model: "a\nb", body: "" }, false)).toMatchObject({ values: { model: "a\nb" } });
});

test("a refused save because the revision is old asks for a reload and keeps the edits; other refusals do not", () => {
  const stale = afterRefusal(new Error("Media settings changed. Reload the page."));
  expect(stale.reload).toBe(true);
  expect(stale.message).toContain("your edits are kept");
  expect(afterRefusal(new Error("Enter model")).reload).toBe(false);
  expect(afterRefusal(new Error("Enter model")).message).toBe("Enter model");
  expect(afterRefusal("odd").reload).toBe(false);
  // The page acts on it: it reads the page again without closing the panel.
  const panel = readFileSync(new URL("../web/MediaSettings.svelte", import.meta.url), "utf8");
  expect(panel).toContain("afterRefusal(e)");
  expect(panel).toMatch(/if \(reload && current\(\)\) \{[^}]*await load\(\)/);
});

test("the line after a save says when another problem keeps media generation off", () => {
  expect(savedNotice("Audio settings saved.", [])).toBe("Audio settings saved.");
  expect(savedNotice("Audio settings saved.", ["[media.image] has an unknown key. Saving the section removes it."])).toBe("Audio settings saved.");
  expect(savedNotice("Audio settings saved.", ["Media generation is off: unknown field …"])).toContain("still off");
  expect(readFileSync(new URL("../web/MediaSettings.svelte", import.meta.url), "utf8")).toContain("savedNotice(done, page.problems)");
});

test("stored values show as the text of their inputs", () => {
  expect(mediaText(undefined)).toBe("");
  expect(mediaText(5000)).toBe("5000");
  expect(mediaText(["completed", "done"])).toBe("completed, done");
  expect(mediaText(["a=1", "b=\"x\""], { field_type: "map" })).toBe("a=1\nb=\"x\"");
  expect(mediaText(true)).toBe("on");
  expect(mediaText(false)).toBe("off");
  expect(mediaText(-0.5)).toBe("-0.5");
  expect(mediaText("x")).toBe("x");
  expect(mediaTitle("video")).toBe("Video");
});

test("the page is offered only when the daemon has both methods, and a paired device never gets it", () => {
  const read = (name: string) => readFileSync(new URL(`../web/${name}`, import.meta.url), "utf8");
  expect(read("workspace.ts")).toContain('mediaSettings = available("flow.media_settings") && available("flow.media_settings_edit");');
  expect(read("device-workspace.ts")).not.toContain("media_settings");
  // The page never renders a stored key: only the flag exists in the wire type.
  const panel = read("MediaSettings.svelte");
  expect(panel).not.toContain("api_key:");
  expect(panel).toContain("section.has_api_key");
  // The warnings of a save are shown, as text.
  // Remove says that a stored key is deleted with the section.
  expect(panel).toContain("The key stored in it is deleted too.");
  // Back while "Confirm removal" is showing still asks about edits that are not saved.
  expect(panel).toContain("if (editing && changed(snapshot, fields()))");
  expect(panel).not.toContain("!removing && changed");
  expect(panel).toContain("apply to new Sessions");
  expect(panel).toContain("receipt.warnings");
  expect(panel).toContain("{#each warnings as text}");
});

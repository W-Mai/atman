import { afterAll, beforeAll, expect, test } from "bun:test";
import { Window } from "happy-dom";
import { createProjectHub, type HubChange, type HubGroup, type HubRow } from "../web/project-hub.ts";
import type { Project } from "../web/project-hub-model.ts";

// The hub's keys and confirmations against a real DOM (happy-dom, dev only); layout-free, so one card is one page.
const names = ["window", "document", "Node", "Element", "HTMLElement", "HTMLButtonElement", "KeyboardEvent", "ResizeObserver", "CSS",
  "requestAnimationFrame", "cancelAnimationFrame"] as const;
const saved = new Map<string, unknown>();
let win: Window;

beforeAll(() => {
  win = new Window({ url: "http://localhost/" });
  const globals = globalThis as Record<string, unknown>;
  for (const name of names) {
    saved.set(name, globals[name]);
    globals[name] = name === "CSS" ? { escape: (value: string) => value } :
      name === "ResizeObserver" ? class { observe() {} disconnect() {} } :
      name === "requestAnimationFrame" ? (run: () => void) => setTimeout(run, 0) :
      name === "cancelAnimationFrame" ? (id: number) => clearTimeout(id) :
      (win as unknown as Record<string, unknown>)[name];
  }
  (win.HTMLElement.prototype as unknown as { getClientRects: () => unknown[] }).getClientRects = () => [{}];
});
afterAll(() => {
  for (const name of names) (globalThis as Record<string, unknown>)[name] = saved.get(name);
  win.close();
});

const record = (name: string, extra: Partial<Project> = {}): Project => ({
  fingerprint: name.padEnd(16, "0"), display_name: name, project_root: "/work/" + name, pinned: false, archived: false,
  last_opened: "2026-12-01T00:00:00Z", ...extra,
});
const group = (name: string, extra: Partial<Project> = {}): HubGroup<HubRow> =>
  ({ root: "/work/" + name, label: name, pinned: false, record: record(name, extra), count: 1, sessions: [{ id: name + "-1", title: name + " session" }] });
const tick = () => new Promise<void>(resolve => setTimeout(resolve, 5));

function mount(groups: HubGroup<HubRow>[], current?: string, write?: () => Promise<string | undefined>, width = 0) {
  const writes: { name: string; change: HubChange }[] = [];
  let time = 1000;
  /** A deliberate second press comes after the lockout. */
  const wait = (ms = 500) => { time += ms; };
  // happy-dom nodes are not the DOM lib types the hub is written against; the test drives them untyped.
  const container: any = win.document.createElement("div");
  // The inspector appears from 96 columns; happy-dom has no layout, so a wide container is declared.
  if (width) Object.defineProperty(container, "clientWidth", { value: width, configurable: true });
  win.document.body.replaceChildren(container);
  const hub = createProjectHub<HubRow>({
    sessionNode: (row) => { const item = win.document.createElement("button") as unknown as HTMLElement; item.className = "session-row"; item.textContent = row.title ?? row.id; return item; },
    currentRoot: () => current, canPin: () => true, canEdit: () => true,
    mutate: async (project, change) => { writes.push({ name: project.display_name, change }); return write ? write() : undefined; },
    refresh: () => {}, now: () => time, loading: () => false, error: () => undefined, directoryControls: () => [],
    sessions: { sort: () => "newest_first", setSort: () => {}, ensure: () => {}, loading: () => false, error: () => undefined, more: () => false, loadMore: () => {} },
  });
  hub.mount(container);
  hub.render(groups);
  const press = async (key: string, target?: any, repeat = false) => {
    const event = new win.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, repeat });
    (target ?? container.querySelector(".ph-card") ?? container.querySelector(".project-hub")).dispatchEvent(event as never);
    await tick();
    return event;
  };
  const text = (selector: string) => container.querySelector(selector)?.textContent ?? "";
  return { container, writes, press, text, wait, render: (next: HubGroup<HubRow>[]) => hub.render(next) };
}

test("a card says MISSING PATH, ARCHIVED, AVAILABLE or UNKNOWN as the terminal does, and shows the newest goal before the title", async () => {
  const withGoal = (name: string, extra: Partial<Project>, goal?: string): HubGroup<HubRow> => ({
    ...group(name, extra), sessions: [{ id: name + "-1", title: name + " session", ...(goal ? { goal } : {}) }],
  });
  // Archived projects sort last and a page holds four cards here, so the archived ones are read from their own mount.
  const archived = mount([
    withGoal("old", { path_available: true, archived: true }),
    // A missing directory wins over archived (project_panel.rs:401 checks the path first).
    withGoal("both", { path_available: false, archived: true }),
  ]);
  const archivedStates = new Map([...archived.container.querySelectorAll(".ph-card")].map((card: any) =>
    [card.querySelector("strong").textContent, card.querySelector(".ph-card-state").textContent]));
  expect(archivedStates.get("old")).toBe("○ ARCHIVED  ·  1 sessions");
  expect(archivedStates.get("both")).toBe("○ MISSING PATH  ·  1 sessions");
  const hub = mount([
    withGoal("gone", { path_available: false }, "Ship the release"),
    withGoal("fine", { path_available: true }), withGoal("older-host", {}),
  ]);
  const cards = [...hub.container.querySelectorAll(".ph-card")] as any[];
  const states = new Map(cards.map((card) => [card.querySelector("strong").textContent, card.querySelector(".ph-card-state").textContent]));
  expect(states.get("gone")).toBe("○ MISSING PATH  ·  1 sessions");
  expect(states.get("fine")).toBe("● AVAILABLE  ·  1 sessions");
  expect(states.get("older-host")).toBe("○ UNKNOWN  ·  1 sessions");
  const summary = (name: string) => cards.find((card) => card.querySelector("strong").textContent === name).querySelector(".ph-card-summary").textContent;
  expect(summary("gone")).toBe("Ship the release");
  expect(summary("fine")).toBe("fine session");
});

test("the inspector shows the goal of the shown Session and where the project keeps its data", async () => {
  const wide = 3000;
  const goal = (name: string, extra: Partial<Project>, session: HubRow): HubGroup<HubRow> => ({ ...group(name, extra), sessions: [session] });
  const field = (hub: ReturnType<typeof mount>, name: string) => {
    const terms = [...hub.container.querySelectorAll(".ph-fields dt")] as any[];
    return terms.find((term) => term.textContent === name)?.nextElementSibling?.textContent;
  };
  const known = mount([goal("a", { storage_scope: "local", path_available: true }, { id: "1", title: "t", goal: "Ship the release" })], undefined, undefined, wide);
  expect(field(known, "GOAL")).toBe("Ship the release");
  expect(field(known, "PROJECT STORAGE")).toBe("LOCAL");
  expect(field(known, "STATE")).toBe("● AVAILABLE");
  const bare = mount([goal("b", { storage_scope: "global" }, { id: "2", title: "t" })], undefined, undefined, wide);
  expect(field(bare, "GOAL")).toBe("No goal saved");
  expect(field(bare, "PROJECT STORAGE")).toBe("GLOBAL");
  const unknown = mount([goal("c", {}, { id: "3", title: "t" })], undefined, undefined, wide);
  expect(field(unknown, "PROJECT STORAGE")).toBe("UNKNOWN");
  // In the Sessions list the goal follows the Session in focus, not the newest one.
  const two = mount([{ ...group("d", { storage_scope: "global" }), sessions: [{ id: "1", title: "first", goal: "Goal one" }, { id: "2", title: "second" }] }], undefined, undefined, wide);
  two.container.querySelector(".ph-card").click();
  await tick();
  expect(field(two, "GOAL")).toBe("Goal one");
});

test("arrows move the selection and Enter on a card opens the project's sessions; Esc returns", async () => {
  const hub = mount([group("a", { pinned: true }), group("b")]);
  expect(hub.container.querySelector(".ph-card")?.getAttribute("aria-current")).toBe("true");
  await hub.press("ArrowRight");
  expect(hub.container.querySelector(".ph-card")?.querySelector("strong")?.textContent).toBe("b");
  hub.container.querySelector(".ph-card").click();
  await tick();
  expect(hub.container.querySelector(".project-hub")?.getAttribute("data-view")).toBe("detail");
  expect(hub.text(".ph-sessions")).toContain("b session");
  await hub.press("Escape", hub.container.querySelector(".ph-sessions button")!);
  expect(hub.container.querySelector(".project-hub")?.getAttribute("data-view")).toBe("grid");
});

test("Archive asks twice, a move in between cancels the question, and the write carries the archive change", async () => {
  const hub = mount([group("a"), group("b")]);
  await hub.press("x");
  expect(hub.text(".ph-actions")).toContain("[X] Confirm");
  await hub.press("ArrowRight");
  expect(hub.text(".ph-actions")).toContain("[X] Archive");
  await hub.press("x");
  hub.wait();
  await hub.press("x");
  expect(hub.writes).toEqual([{ name: "b", change: { kind: "archive", archived: true } }]);
});

test("Delete says why it is not allowed, and only an archived project that is not in use gets a confirm", async () => {
  const live = mount([group("a")]);
  await live.press("Delete");
  expect(live.text(".ph-notice")).toBe("Archive this project before deleting it");
  expect(live.writes).toEqual([]);
  const used = mount([group("a", { archived: true })], "/work/a");
  await used.press("Delete");
  expect(used.text(".ph-notice")).toBe("Switch away before deleting the active project");
  const old = mount([group("a", { archived: true })]);
  await old.press("Delete");
  expect(old.text(".ph-actions")).toContain("[Del] Confirm");
  old.wait();
  await old.press("Delete");
  expect(old.writes).toEqual([{ name: "a", change: { kind: "delete" } }]);
});

test("a key typed into a text field and Backspace inside the session list never reach the project actions", async () => {
  const hub = mount([group("a")]);
  const field: any = win.document.createElement("input");
  hub.container.querySelector(".project-hub")!.append(field);
  await hub.press("x", field);
  expect(hub.text(".ph-actions")).not.toContain("Confirm");
  hub.container.querySelector(".ph-card").click();
  await tick();
  await hub.press("Backspace", hub.container.querySelector(".ph-sessions button")!);
  expect(hub.writes).toEqual([]);
  expect(hub.text(".ph-notice")).toBe("");
});

test("Sort S cycles newest, oldest, name and the grid reorders with the selection kept", async () => {
  const hub = mount([group("a", { last_opened: "2026-12-03T00:00:00Z" }), group("b", { last_opened: "2026-12-01T00:00:00Z" })]);
  const first = () => hub.container.querySelector(".ph-card strong")?.textContent;
  expect(first()).toBe("a");
  await hub.press("s");
  expect(hub.text(".ph-sort-label")).toBe("Oldest first");
  // The selection (a) stays; in the new order it is last, so one step left reaches b.
  expect(first()).toBe("a");
  await hub.press("ArrowLeft");
  expect(first()).toBe("b");
});

test("a held key never confirms Archive or Delete: the auto-repeat keydown is not a second press", async () => {
  const hub = mount([group("a")]);
  await hub.press("x");
  expect(hub.text(".ph-actions")).toContain("[X] Confirm");
  await hub.press("x", undefined, true);
  await hub.press("x", undefined, true);
  expect(hub.writes).toEqual([]);
  expect(hub.text(".ph-actions")).toContain("[X] Confirm");
  const old = mount([group("b", { archived: true })]);
  await old.press("Delete");
  await old.press("Delete", undefined, true);
  expect(old.writes).toEqual([]);
  // Enter held on the focused Confirm button repeats its click; the repeat is stopped before it clicks.
  const button = old.container.querySelector('[data-action="delete"]');
  const held = await old.press("Enter", button, true);
  expect(held.defaultPrevented).toBe(true);
  expect(old.writes).toEqual([]);
});

test("a double click on Archive or Delete only asks; a click after the lockout confirms", async () => {
  const hub = mount([group("a", { archived: true })]);
  const del = () => hub.container.querySelector('[data-action="delete"]');
  del().click();
  hub.wait(50);
  del().click(); // the second click of a double click lands on "[Del] Confirm"
  await tick();
  expect(hub.writes).toEqual([]);
  expect(hub.text(".ph-actions")).toContain("[Del] Confirm");
  hub.wait();
  del().click();
  await tick();
  expect(hub.writes).toEqual([{ name: "a", change: { kind: "delete" } }]);
  const fresh = mount([group("b")]);
  const archive = () => fresh.container.querySelector('[data-action="archive"]');
  archive().click();
  fresh.wait(50);
  archive().click();
  await tick();
  expect(fresh.writes).toEqual([]);
  // A quick key press right after arming by click is the same gesture.
  await fresh.press("x");
  expect(fresh.writes).toEqual([]);
});

test("when the open project leaves the directory the hub goes back to the grid and says so, never showing a neighbour's detail", async () => {
  const hub = mount([group("a"), group("b"), group("c")]);
  await hub.press("ArrowRight");
  hub.container.querySelector(".ph-card").click();
  await tick();
  expect(hub.container.querySelector(".project-hub")?.getAttribute("data-view")).toBe("detail");
  expect(hub.text(".ph-eyebrow")).toContain("/  B");
  hub.render([group("a"), group("c")]); // another client deleted b
  await tick();
  expect(hub.container.querySelector(".project-hub")?.getAttribute("data-view")).toBe("grid");
  expect(hub.text(".ph-notice")).toBe("That project is no longer in the directory");
  // A refresh that keeps the project leaves the detail alone.
  const kept = mount([group("a"), group("b")]);
  kept.container.querySelector(".ph-card").click();
  await tick();
  kept.render([group("a"), group("b"), group("z")]);
  expect(kept.container.querySelector(".project-hub")?.getAttribute("data-view")).toBe("detail");
});

test("a write that fails after the user moved on is named for its project, and the focus stays where the user put it", async () => {
  let release: (message?: string) => void = () => {};
  const slow = mount([group("a"), group("b")], undefined, () => new Promise<string | undefined>((resolve) => { release = resolve; }));
  await slow.press("x");
  slow.wait();
  await slow.press("x"); // the write for a is now in flight
  await slow.press("ArrowRight"); // the user goes on to b; the card takes focus
  const onB = slow.container.querySelector('[data-key^="b"]');
  onB.focus();
  release("Daemon said no");
  await tick();
  expect(win.document.activeElement).toBe(slow.container.querySelector('[data-key^="b"]'));
  expect(slow.text(".ph-notice")).toBe("a: Daemon said no");
  // Without moving, the failure shows plainly and the action button keeps the focus.
  const still = mount([group("c")], undefined, async () => "No");
  await still.press("x");
  still.wait();
  await still.press("x");
  await tick();
  expect(still.text(".ph-notice")).toBe("No");
  expect(win.document.activeElement?.getAttribute("data-action")).toBe("archive");
});

test("Backspace is not a delete key in the grid; only Delete is, as in the terminal", async () => {
  const hub = mount([group("a", { archived: true })]);
  await hub.press("Backspace");
  expect(hub.text(".ph-actions")).not.toContain("Confirm");
  hub.wait();
  await hub.press("Backspace");
  expect(hub.writes).toEqual([]);
  await hub.press("Delete");
  expect(hub.text(".ph-actions")).toContain("[Del] Confirm");
});

test("resizing across 96 columns toggles the project inspector", async () => {
  const listeners = new Set<() => void>();
  const savedObserver = globalThis.ResizeObserver;
  let width = 600;
  globalThis.ResizeObserver = class {
    constructor(private readonly callback: () => void) {}
    observe(target: Element) {
      listeners.add(this.callback);
      Object.defineProperty(target, "clientWidth", { get: () => width, configurable: true });
    }
    disconnect() { listeners.delete(this.callback); }
  } as unknown as typeof ResizeObserver;
  try {
    const hub = mount([group("alpha", { path_available: true })], undefined, undefined, width);
    await tick();
    expect(Boolean(hub.container.querySelector(".ph-inspector"))).toBe(false);
    width = 3000;
    for (const notify of [...listeners]) notify();
    await tick();
    expect(hub.container.querySelector(".ph-inspector")?.textContent).toContain("PROJECTalpha");
    width = 600;
    for (const notify of [...listeners]) notify();
    await tick();
    expect(Boolean(hub.container.querySelector(".ph-inspector"))).toBe(false);
  } finally {
    globalThis.ResizeObserver = savedObserver;
  }
});

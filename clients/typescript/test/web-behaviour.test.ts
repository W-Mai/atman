import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { Window } from "happy-dom";

/**
 * Behaviour of the style sheets in a DOM: the real CSS (tokens, shell, rail, app and the conversation bar) is loaded into happy-dom,
 * which resolves the cascade, var() and @media for a given viewport width. Each test reads computed values, not source text.
 */
const read = (path: string) => readFileSync(new URL(`../web/${path}`, import.meta.url), "utf8");
const pane = read("ConversationPane.svelte");
// A Svelte <style> block: drop the :global() wrappers, the scoping is not part of the cascade under test.
const paneStyle = pane.slice(pane.indexOf("<style>") + 7, pane.indexOf("</style>")).replace(/:global\(([^()]*(?:\([^()]*\)[^()]*)*)\)/g, "$1");
const css = ["tokens.css", "app.css", "shell.css", "rail.css"].map(read).join("\n") + paneStyle;

function page(width: number, theme: "dark" | "light", body: string) {
  const win = new Window({ url: "http://localhost/", width, height: 900 });
  win.document.head.innerHTML = `<style>${css}</style>`;
  win.document.documentElement.setAttribute("data-theme", theme);
  win.document.body.innerHTML = body;
  return {
    win,
    doc: win.document,
    style: (selector: string) => win.getComputedStyle(win.document.querySelector(selector)!),
  };
}

const bar = `<div class="transcript-nav"><button><span>↻</span><span class="bar-label">refresh</span></button></div>`;

for (const theme of ["dark", "light"] as const) {
  test(`${theme}: the session bar is sticky, opaque and above the text it covers`, () => {
    const { style } = page(1440, theme, bar);
    const nav = style(".transcript-nav");
    expect(nav.position).toBe("sticky");
    expect(["", "transparent", "none", "rgba(0, 0, 0, 0)"]).not.toContain(nav.backgroundColor);
    expect(nav.backgroundColor).toBe(style(":root").getPropertyValue("--surface").trim());
    expect(Number(nav.zIndex)).toBeGreaterThan(0);
  });
}

test("the session bar labels are shown from 624px up and hidden below, where the buttons are equal 44px glyph targets", () => {
  expect(page(700, "dark", bar).style(".bar-label").display).not.toBe("none");
  const narrow = page(600, "dark", bar);
  expect(narrow.style(".bar-label").display).toBe("none");
  expect(narrow.style(".transcript-nav button").inlineSize).toBe("44px");
});

test("every session bar button is the same width", () => {
  const { style } = page(1440, "dark", `<div class="transcript-nav"><button id="a"><span class="bar-label">history</span></button><button id="b"><span class="bar-label">branches</span></button></div>`);
  expect(style("#a").inlineSize).toBe(style("#b").inlineSize);
  expect(style("#a").inlineSize).toMatch(/\d+ch$/);
});

const shell = `<div class="shell projects-collapsed"><div class="topbar"><div class="brand"><span class="brand-chip"></span><span class="brand-word"></span></div>` +
  `<button class="sidebar-toggle"></button></div><aside class="sidebar"></aside><div class="projects-reveal"><button class="icon">P</button></div></div>`;

test("a collapsed rail is one narrow column from 936px: only the mark, no toggle, the P block is the way back", () => {
  const { style } = page(1440, "dark", shell);
  expect(style(".shell").getPropertyValue("--projects-width")).toBe("2.85rem");
  expect(style(".sidebar-toggle").display).toBe("none");
  expect(style(".brand-word").display).toBe("none");
  expect(style(".brand").getPropertyValue("padding-inline")).toBe("0");
  expect(style(".brand").justifyContent).toBe("center");
  expect(style(".sidebar").display).toBe("none");
  expect(style(".projects-reveal").display).toBe("grid");
});

for (const width of [935, 700]) {
  test(`under 936px (${width}) the collapsed class changes nothing: the toggle stays so the drawer can still be opened`, () => {
    const { style } = page(width, "dark", shell);
    expect(style(".sidebar-toggle").display).not.toBe("none");
    expect(style(".brand-word").display).not.toBe("none");
    expect(style(".brand").getPropertyValue("padding-inline")).not.toBe("0");
    expect(style(".shell").getPropertyValue("--projects-width")).toBe("0rem");
    expect(style(".projects-reveal").display).toBe("none");
  });
}

test("the sort caption lets clicks through to the select under it, and the sort row is shown", () => {
  const { style } = page(1440, "dark", `<div class="project-session-controls"><div class="project-session-sort"><span class="sort-caption">Sort</span><select></select></div></div>`);
  expect(style(".sort-caption").pointerEvents).toBe("none");
  expect(style(".project-session-controls").display).not.toBe("none");
  expect(style(".project-session-sort select").inlineSize).toBe("100%");
});

test("the loading sweep moves: the mark's animation names a keyframes rule that exists and moves the bar", () => {
  const { doc } = page(1440, "dark", `<span class="loading-mark"></span>`);
  const rules = [...doc.styleSheets[0]!.cssRules] as unknown as { name?: string; cssText: string; selectorText?: string; style?: { getPropertyValue(n: string): string } }[];
  const sweep = rules.find((rule) => rule.selectorText === ".loading-mark::after");
  const named = sweep?.style?.getPropertyValue("animation").match(/^\s*([\w-]+)/)?.[1];
  expect(named).toBe("loading-sweep");
  const frames = rules.find((rule) => rule.name === named);
  expect(frames).toBeDefined();
  expect(frames!.cssText).toContain("translateX");
});

test("a session row's actions cover the title line only, never the latest-output line", () => {
  const { style } = page(1440, "dark", `<div class="project-session-actions"><button class="session-row"></button><div class="session-actions"><button class="session-panel-launch">⋯</button></div></div>`);
  // Hover-capable pointer: the actions float over the end of the row, 1px margin + 4px padding + a 20px title line, centred in 28px.
  const actions = style(".session-actions");
  expect(actions.position).toBe("absolute");
  expect(actions.blockSize).toBe("28px");
  expect(actions.insetBlockStart || actions.top).toBe("1px");
  expect(actions.bottom === "" || actions.bottom === "auto").toBe(true);
  expect(style(".session-panel-launch").blockSize).toBe("100%");
});

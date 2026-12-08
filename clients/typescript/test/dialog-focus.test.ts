import { afterAll, beforeAll, beforeEach, expect, test } from "bun:test";
import { Window } from "happy-dom";
import { keepDialogFocus, keepPageFocus } from "../web/dialog-focus.ts";

// A real DOM (happy-dom, dev only) with the globals the keepers read. Restored after this file so other tests see none.
const names = ["window", "document", "Node", "Element", "HTMLElement", "HTMLButtonElement", "HTMLDialogElement", "MutationObserver"] as const;
const saved = new Map<string, unknown>();
let win: Window;

beforeAll(() => {
  win = new Window({ url: "http://localhost/" });
  for (const name of names) {
    saved.set(name, (globalThis as Record<string, unknown>)[name]);
    (globalThis as Record<string, unknown>)[name] = name === "window" ? win : (win as unknown as Record<string, unknown>)[name === "document" ? "document" : name];
  }
  // The layout-free DOM has no boxes: every connected element counts as shown, as the keepers expect from a browser.
  (win.HTMLElement.prototype as unknown as { getClientRects: (this: { isConnected: boolean }) => unknown[] }).getClientRects = function () { return this.isConnected ? [{}] : []; };
});
afterAll(() => {
  for (const name of names) (globalThis as Record<string, unknown>)[name] = saved.get(name);
  win.close();
});
beforeEach(() => { win.document.body.innerHTML = ""; });

const tick = () => new Promise<void>(resolve => setTimeout(resolve, 5));
const active = () => win.document.activeElement as unknown as HTMLElement;

/** What a browser does when the focused control becomes disabled: the focus falls to the page. */
const disable = async (button: HTMLButtonElement, disabled: boolean) => {
  if (disabled && active() === (button as unknown)) button.blur();
  button.disabled = disabled;
  await tick();
};

function windowWith(markup: string) {
  const outside = win.document.createElement("textarea");
  outside.id = "box";
  win.document.body.append(outside);
  const dialog = win.document.createElement("dialog") as unknown as HTMLDialogElement;
  dialog.innerHTML = markup;
  win.document.body.append(dialog as never);
  dialog.setAttribute("open", "");
  return { dialog, outside: outside as unknown as HTMLElement, stop: keepDialogFocus(dialog) };
}
const get = (root: ParentNode, selector: string) => root.querySelector(selector) as HTMLElement;

test("a window keeps the focus on Refresh: it comes back once the button is usable again", async () => {
  const { dialog, stop } = windowWith('<button aria-label="Close">×</button><button id="refresh">Refresh</button>');
  const refresh = get(dialog, "#refresh") as HTMLButtonElement;
  refresh.focus();
  await disable(refresh, true);
  expect(active().tagName).toBe("BODY");
  await disable(refresh, false);
  expect(active()).toBe(refresh as unknown as HTMLElement);
  stop();
});

test("a control that leaves the window hands the focus to the first control that is not Close", async () => {
  const { dialog, stop } = windowWith('<button aria-label="Close">×</button><button id="cancel">Cancel</button><input id="name">');
  const cancel = get(dialog, "#cancel");
  cancel.focus();
  cancel.blur();
  cancel.remove();
  await tick();
  expect(active().id).toBe("name");
  stop();
});

test("focus the user moved to the message box is not pulled back, even after a later blur to the page", async () => {
  const { dialog, outside, stop } = windowWith('<button aria-label="Close">×</button><button id="refresh">Refresh</button>');
  const refresh = get(dialog, "#refresh") as HTMLButtonElement;
  refresh.focus();
  outside.focus();            // the user clicks the message box
  outside.blur();             // then blank page: focus falls to the body
  await tick();
  expect(active().tagName).toBe("BODY");
  await disable(refresh, true); // the window updates in the background
  await disable(refresh, false);
  expect(active().tagName).toBe("BODY");
  stop();
});

test("the page keeper returns to the control with the same aria-label after the list is drawn again", async () => {
  win.document.body.innerHTML = '<div id="list"><button aria-label="Sort newest">Newest</button></div><textarea id="box"></textarea>';
  const stop = keepPageFocus(win.document.body as unknown as HTMLElement);
  const list = get(win.document.body as unknown as ParentNode, "#list");
  const first = get(list, "button");
  first.focus();
  first.blur();
  list.innerHTML = '<button aria-label="Sort newest">Newest</button>';
  await tick();
  expect(active()).toBe(get(list, "button"));
  stop();
});

test("the page keeper lets go when the user focuses another control first", async () => {
  win.document.body.innerHTML = '<div id="list"><button aria-label="Sort newest">Newest</button></div><textarea id="box"></textarea>';
  const stop = keepPageFocus(win.document.body as unknown as HTMLElement);
  const list = get(win.document.body as unknown as ParentNode, "#list");
  get(list, "button").focus();
  const box = get(win.document.body as unknown as ParentNode, "#box");
  box.focus();
  expect(active()).toBe(box);
  list.innerHTML = '<button aria-label="Sort newest">Newest</button>';
  await tick();
  expect(active()).toBe(box);
  stop();
});

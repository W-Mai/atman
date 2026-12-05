import { mediaPanelTabs } from "./shell-layout.ts";
import { cascadePanel, clampPanel, consoleUnderPanel, panelCanvas, panelGap, PanelSpring } from "./flow-window-geometry.ts";
import type { PanelRect } from "./flow-window-geometry.ts";

type Panel = {
  key: string;
  node: HTMLElement;
  header: HTMLElement;
  heading: HTMLElement;
  content: HTMLElement;
  feedback: HTMLElement;
  maximize: HTMLButtonElement;
  promote: HTMLButtonElement;
  hint: HTMLElement;
  maximized: boolean;
  preferred: PanelRect;
  displayed: PanelRect;
  retire: () => void;
};

function panelBody(label: string) {
  const pane = document.createElement("div");
  pane.className = "content flow-window-content";
  pane.tabIndex = 0;
  pane.setAttribute("role", "region");
  pane.setAttribute("aria-label", `${label} transcript`);
  const feedback = document.createElement("div");
  feedback.className = "flow-window-status";
  feedback.setAttribute("role", "status");
  return { pane, feedback };
}

export function flowWindows(main: HTMLElement, content: HTMLElement, status: HTMLElement, composer: HTMLElement,
  select: (key?: string) => void, promote?: (key: string) => void) {
  const layer = main.querySelector<HTMLElement>(".flow-window-layer")!;
  const shell = main.closest<HTMLElement>(".shell")!;
  const sidebar = shell.querySelector<HTMLElement>(".sidebar")!;
  const narrow = matchMedia(mediaPanelTabs);
  const reduce = matchMedia("(prefers-reduced-motion: reduce)");
  const lifetime = new AbortController();
  const remembered = new Map<string, PanelRect>();
  const panels = new Map<string, Panel>();
  let active: Panel | undefined;
  let ordinal = 0;
  let z = 0;
  let frame = 0;
  let last = 0;
  let motion: PanelSpring | undefined;
  let adjusted: Panel | undefined;
  let geometry: { panel: Panel; resize: boolean; original: PanelRect; wasMaximized: boolean; from: HTMLElement;
    pointer?: {id: number; handle: HTMLElement; events: AbortController};
    step?: {width:number; height:number};
  } | undefined;

  function dimensions() {
    return { width: layer.clientWidth, height: layer.clientHeight };
  }

  function bounds() {
    return panelCanvas(dimensions(), composer.offsetHeight);
  }

  function position(node: HTMLElement, rect: PanelRect): void {
    node.style.setProperty("--panel-x", `${rect.x}px`);
    node.style.setProperty("--panel-y", `${rect.y}px`);
    node.style.setProperty("--panel-width", `${rect.width}px`);
    node.style.setProperty("--panel-height", `${rect.height}px`);
  }

  function apply(now: number): void {
    frame = 0;
    const immediate = geometry !== undefined || (active !== undefined && active === adjusted);
    adjusted = undefined;
    for (const command of cycleCommands) command.disabled = !panels.size;
    const desktop = !narrow.matches;
    const mapped = layer.hasAttribute("hidden");
    content.inert = mapped || (active !== undefined && !desktop);
    status.inert = mapped || (active !== undefined && !desktop);
    if (mapped) {
      finishGeometry(true);
      motion = undefined;
      main.classList.remove("flow-console-motion");
      composer.classList.remove("flow-console-positioned");
      return;
    }
    main.style.setProperty("--panel-console-height", `${composer.offsetHeight}px`);
    for (const panel of panels.values()) {
      panel.node.inert = !desktop && panel !== active;
      panel.node.classList.toggle("active", panel === active);
      if (desktop) {
        panel.displayed = panel.maximized ? { x: 0, y: 0, ...bounds() } : clampPanel(panel.preferred, bounds());
        position(panel.node, panel.displayed);
      }
    }
    if (narrow.matches || (!active && !motion)) {
      composer.classList.remove("flow-console-positioned");
      main.classList.remove("flow-console-motion");
      motion = undefined;
      return;
    }
    const workspace = dimensions();
    const measured = composer.getBoundingClientRect();
    const height = composer.offsetHeight;
    const origin = layer.getBoundingClientRect();
    motion ??= new PanelSpring({ x: 0, y: measured.top - origin.top, width: measured.width, height });
    // Animate the composer slot; its inner form retains its existing maximum width.
    const target = active
      ? consoleUnderPanel(active.displayed, workspace, { width: workspace.width, height })
      : { x: 0, y: workspace.height - height, width: workspace.width, height };
    const displayed = reduce.matches || immediate ? motion.snap(target) : motion.advance(target, (now - last) / 1000);
    last = now;
    position(composer, displayed);
    composer.style.setProperty("--panel-scale-y", String(height ? displayed.height / height : 1));
    composer.classList.add("flow-console-positioned");
    main.classList.add("flow-console-motion");
    if (displayed !== target) queue();
    else if (!active) {
      composer.classList.remove("flow-console-positioned");
      main.classList.remove("flow-console-motion");
      motion = undefined;
    }
  }

  function queue(): void {
    if (!frame && !lifetime.signal.aborted) frame = requestAnimationFrame(apply);
  }

  function focus(panel?: Panel): void {
    if (panel === active) return;
    finishGeometry(true);
    active = panel;
    if (panel) panel.node.style.zIndex = String(++z);
    for (const candidate of panels.values()) candidate.node.classList.toggle("active", candidate === panel);
    select(panel?.key);
    if (narrow.matches) {
      for (const candidate of panels.values()) candidate.node.inert = candidate !== panel;
      content.inert = status.inert = panel !== undefined;
    }
    queue();
  }

  function move(panel: Panel, resize: boolean, dx: number, dy: number, origin: PanelRect): void {
    adjusted = panel;
    const canvas = bounds();
    panel.maximized = false;
    paintControls(panel);
    panel.preferred = clampPanel(resize ? {
      ...origin,
      width: Math.min(origin.width + dx, canvas.width - origin.x - panelGap),
      height: Math.min(origin.height + dy, canvas.height - origin.y - panelGap),
    } : { ...origin, x: origin.x + dx, y: origin.y + dy }, canvas);
    queue();
  }

  function pointer(panel: Panel, handle: HTMLElement, resizing: boolean): void {
    handle.addEventListener("pointerdown", (event) => {
      if (geometry || narrow.matches || !event.isPrimary || event.button !== 0 || (event.target as Element).closest("button") !== (resizing ? handle : null)) return;
      focus(panel);
      const start = panel.displayed;
      const { clientX: x, clientY: y, pointerId: id } = event;
      const original = panel.preferred, wasMaximized = panel.maximized;
      const events = new AbortController();
      geometry = {panel, resize:resizing, original, wasMaximized, from:handle, pointer:{id,handle,events}};
      handle.setPointerCapture(id);
      function update(next: PointerEvent) {
        if (next.pointerId !== id) return;
        if (next.clientX === x && next.clientY === y) {
          panel.preferred = original; panel.maximized = wasMaximized;
          adjusted = panel;
          paintControls(panel); queue();
        } else move(panel, resizing, next.clientX - x, next.clientY - y, start);
      }
      const options = {signal:events.signal};
      handle.addEventListener("pointermove", update, options);
      handle.addEventListener("pointerup", next => {
        if (next.pointerId === id) { update(next); finishGeometry(false); }
      }, options);
      const cancel = (next: PointerEvent) => { if (next.pointerId === id) finishGeometry(true); };
      handle.addEventListener("pointercancel", cancel, options);
      handle.addEventListener("lostpointercapture", cancel, options);
      queue();
    });
  }

  function paintControls(panel: Panel): void {
    const label = panel.maximized ? "Restore panel size" : "Maximize panel";
    panel.maximize.title = label + " (F10)";
    panel.maximize.setAttribute("aria-label", label);
    panel.maximize.setAttribute("aria-pressed", String(panel.maximized));
    panel.maximize.textContent = panel.maximized ? "▣" : "□";
  }

  function maximize(panel: Panel): void {
    if (narrow.matches) return;
    finishGeometry(true);
    focus(panel);
    panel.maximized = !panel.maximized;
    paintControls(panel);
    queue();
  }

  function finishGeometry(cancel: boolean): void {
    if (!geometry) return;
    const { panel, original, wasMaximized, pointer } = geometry;
    geometry = undefined;
    if (pointer) {
      pointer.events.abort();
      if (pointer.handle.hasPointerCapture(pointer.id)) pointer.handle.releasePointerCapture(pointer.id);
    }
    panel.hint.hidden = true;
    if (cancel) { panel.preferred = original; panel.maximized = wasMaximized; }
    paintControls(panel);
    queue();
  }

  function cycle(backwards: boolean): void {
    const entries = [...panels.values()].sort((a,b) => a.key.localeCompare(b.key));
    const targets = [content, ...entries.map(p => p.content)];
    if (sidebar.getClientRects().length && !sidebar.closest("[inert]")) targets.push(sidebar);
    const at = sidebar.contains(document.activeElement) ? targets.indexOf(sidebar) :
      active ? targets.indexOf(active.content) : 0;
    const next = targets[(at + targets.length + (backwards ? -1 : 1)) % targets.length]!;
    if (next === sidebar) { sidebar.focus({preventScroll:true}); return; }
    focus(entries.find(p => p.content === next));
    next.focus({preventScroll:true});
  }

  function close(panel: Panel): void {
    if (geometry?.panel === panel) finishGeometry(true);
    panels.delete(panel.key);
    remembered.delete(panel.key);
    remembered.set(panel.key, panel.preferred);
    if (remembered.size > 24) remembered.delete(remembered.keys().next().value!);
    const wasActive = active === panel;
    panel.retire();
    panel.node.remove();
    if (wasActive) {
      const next = [...panels.values()].sort((a, b) => Number(b.node.style.zIndex) - Number(a.node.style.zIndex))[0];
      focus(next);
      (next?.content ?? content).focus({ preventScroll: true });
    }
    queue();
  }

  const cycleCommands = [false, true].map(backwards => {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "command-action";
    button.dataset.command = backwards ? "previous-window" : "next-window";
    button.textContent = backwards ? "Previous window" : "Next window";
    button.disabled = true;
    button.onclick = () => { if (!layer.hidden) cycle(backwards); };
    layer.append(button);
    return button;
  });
  const resize = new ResizeObserver(queue);
  resize.observe(layer);
  resize.observe(composer);
  narrow.addEventListener("change", () => { finishGeometry(true); queue(); }, { signal: lifetime.signal });
  reduce.addEventListener("change", queue, { signal: lifetime.signal });
  content.addEventListener("pointerdown", () => focus(), { signal: lifetime.signal });
  content.addEventListener("focus", () => focus(), { signal: lifetime.signal });
  shell.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || layer.hidden || main.closest("[inert]") ||
        !(event.target instanceof HTMLElement) || event.target.closest("dialog") || document.querySelector("dialog[open]")) return;
    if (!main.contains(event.target) && !sidebar.contains(event.target)) return;
    if (geometry) {
      const {panel, resize: resizing, from, step} = geometry;
      const delta = step && arrowDelta(event.key,step);
      if (delta) {
        move(panel, resizing, delta[0], delta[1], panel.preferred);
      } else if (event.key === "Escape" || event.key === "Enter") {
        finishGeometry(event.key === "Escape");
        if (from.isConnected) from.focus({preventScroll:true});
      }
      event.preventDefault(); event.stopPropagation(); return;
    }
    if (event.ctrlKey && !event.altKey && !event.metaKey && event.key === "Tab" && panels.size) {
      event.preventDefault(); event.stopPropagation(); cycle(event.shiftKey); return;
    }
    if (!active || !main.contains(event.target)) return;
    if (event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key === "Enter") {
      event.preventDefault(); event.stopPropagation();
      if (!event.repeat && !active.promote.hidden) promote?.(active.key);
      return;
    }
    if (!narrow.matches && !event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey &&
        ["F6", "F7", "F10"].includes(event.key)) {
      event.preventDefault(); event.stopPropagation();
      if (event.repeat) return;
      if (event.key === "F10") { maximize(active); return; }
      const resizing = event.key === "F7";
      const step = keyboardStep(active);
      geometry = {panel:active, resize:resizing, original:active.preferred, wasMaximized:active.maximized, from:event.target, step};
      active.preferred = active.displayed; active.maximized = false;
      paintControls(active);
      active.hint.textContent = (resizing ? "Resize" : "Move") + " · Arrows · Enter / Esc";
      active.hint.hidden = false;
      active.header.focus({preventScroll:true});
      queue();
      return;
    }
  }, { capture: true, signal: lifetime.signal });
  function keyboardStep(panel: Panel) {
    const probe = document.createElement("span");
    probe.style.cssText = "position:absolute;visibility:hidden;width:2ch;height:1lh;pointer-events:none";
    panel.content.append(probe);
    const step = probe.getBoundingClientRect();
    probe.remove();
    return step;
  }
  function arrowDelta(key: string, step: {width:number; height:number}): [number, number] | undefined {
    switch (key) {
      case "ArrowLeft": return [-step.width,0];
      case "ArrowRight": return [step.width,0];
      case "ArrowUp": return [0,-step.height];
      case "ArrowDown": return [0,step.height];
    }
  }
  main.addEventListener("keydown", (event) => {
    if (layer.hidden || (event.target instanceof Element && event.target.closest("dialog"))) return;
    if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || !active ||
        !(event.target instanceof Node) || (!layer.contains(event.target) && !composer.contains(event.target))) return;
    event.preventDefault();
    close(active);
  }, { signal: lifetime.signal });

  return {
    close(key: string): void {
      const panel = panels.get(key);
      if (panel) close(panel);
    },
    open(key: string, label: string, launch: (pane: HTMLElement, status: HTMLElement) => () => void, promotable = false): boolean {
      const old = panels.get(key);
      if (old) {
        focus(old);
        old.content.focus({ preventScroll: true });
        return true;
      }
      if (panels.size >= 8) return false;
      const node = document.createElement("section");
      node.className = "flow-window";
      node.setAttribute("aria-label", label);
      const header = document.createElement("header");
      header.tabIndex = 0;
      header.setAttribute("aria-label", `Move ${label}`);
      const heading = document.createElement("span");
      heading.textContent = label;
      const dismiss = document.createElement("button");
      dismiss.type = "button";
      dismiss.textContent = "×";
      dismiss.title = "Close panel";
      dismiss.setAttribute("aria-label", dismiss.title);
      const expand = document.createElement("button");
      expand.type = "button"; expand.className = "panel-maximize";
      const toMain = document.createElement("button");
      toMain.type = "button"; toMain.textContent = "↗"; toMain.hidden = !promote || !promotable;
      toMain.title = "Move to main view (Ctrl Enter)"; toMain.setAttribute("aria-label", "Move to main view");
      const hint = document.createElement("small");
      hint.setAttribute("role", "status"); hint.hidden = true;
      header.append(heading, hint, toMain, expand, dismiss);
      const { pane, feedback } = panelBody(label);
      const grip = document.createElement("button");
      grip.type = "button";
      grip.textContent = "◢";
      grip.className = "flow-window-resize";
      grip.setAttribute("aria-label", "Resize panel with arrow keys");
      node.append(header, pane, feedback, grip);
      layer.append(node);
      const preferred = remembered.get(key) ?? cascadePanel(ordinal++, bounds());
      const panel = { key, node, header, heading, hint, maximize: expand, promote: toMain, maximized: false, content: pane, feedback, preferred, displayed: preferred, retire: launch(pane, feedback) };
      panels.set(key, panel);
      node.addEventListener("pointerdown", () => focus(panel));
      node.addEventListener("focusin", () => focus(panel));
      paintControls(panel);
      expand.onclick = () => maximize(panel);
      toMain.onclick = () => promote?.(panel.key);
      header.ondblclick = event => { if (!(event.target as Element).closest("button")) maximize(panel); };
      dismiss.onclick = () => close(panel);
      pointer(panel, header, false);
      pointer(panel, grip, true);
      for (const handle of [header, grip]) handle.addEventListener("keydown", (event) => {
        if (narrow.matches || event.target !== handle || !event.key.startsWith("Arrow")) return;
        const delta = arrowDelta(event.key,keyboardStep(panel));
        if (!delta) return;
        const [dx,dy] = delta;
        event.preventDefault();
        move(panel, handle === grip, dx, dy, panel.maximized ? panel.displayed : panel.preferred);
      });
      focus(panel);
      pane.focus({ preventScroll: true });
      return true;
    },
    replace(key: string, next: string, label: string, launch: (pane: HTMLElement, status: HTMLElement) => () => void): HTMLElement | undefined {
      const panel = panels.get(key);
      if (!panel || panels.has(next)) return;
      if (geometry?.panel === panel) finishGeometry(true);
      const { pane, feedback } = panelBody(label);
      const retire = launch(pane, feedback);
      const hadFocus = panel.node.contains(document.activeElement);
      panel.retire();
      panels.delete(key);
      panel.content.replaceWith(pane);
      panel.feedback.replaceWith(feedback);
      panel.key = next;
      panel.promote.hidden = !promote;
      panel.content = pane;
      panel.feedback = feedback;
      panel.retire = retire;
      panel.node.setAttribute("aria-label", label);
      panel.header.setAttribute("aria-label", `Move ${label}`);
      panel.heading.textContent = label;
      panels.set(next, panel);
      if (active === panel) {
        select(next);
        if (hadFocus) pane.focus({ preventScroll: true });
      }
      queue();
      return pane;
    },
    main(): void { focus(); },
    focus(key: string): void {
      const panel = panels.get(key);
      if (panel) focus(panel);
    },
    activeContent(): HTMLElement | undefined { return active?.content; },
    reset(): void {
      finishGeometry(true);
      for (const panel of panels.values()) {
        panel.retire();
        panel.node.remove();
      }
      const hadActive = active !== undefined;
      panels.clear();
      remembered.clear();
      active = undefined;
      ordinal = z = 0;
      if (hadActive) select();
      queue();
    },
    destroy(): void {
      this.reset();
      lifetime.abort();
      resize.disconnect();
      for (const command of cycleCommands) command.remove();
      cancelAnimationFrame(frame);
      finishGeometry(true);
      composer.classList.remove("flow-console-positioned");
      main.classList.remove("flow-console-motion");
    },
  };
}
